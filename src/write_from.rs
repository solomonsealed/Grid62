//! Sample a geographic source into each participating projection in one session.

use std::{ops::Range, path::PathBuf};

use icechunk::Store;
use proj4rs::{Proj, adaptors::transform_xy};

use crate::{
    Error, GridError, Level, Result, SnapshotId, Window, World, Zone, chunks,
    commit::{commit_alone, folder},
    grid::{longitude_span, wrap},
    metadata,
};

// Candidate cells of one eager import.
const LIMIT: usize = 1 << 28;

/// Values at cell centres.
pub(crate) trait Source {
    /// Take longitude and latitude in degrees.
    fn sample(&mut self, lon: f64, lat: f64) -> Result<Option<f32>>;

    /// A UTM zone whose cells this source can locate without a projection.
    fn zone(&self) -> Option<Zone> {
        None
    }

    /// Take easting and signed northing in metres, in [`Self::zone`].
    fn sample_projected(&mut self, _x: f64, _y: f64) -> Result<Option<f32>> {
        Ok(None)
    }
}

impl<F: FnMut(f64, f64) -> Option<f32>> Source for F {
    fn sample(&mut self, lon: f64, lat: f64) -> Result<Option<f32>> {
        Ok(self(lon, lat))
    }
}

/// A single geographic import pinned to a writable Icechunk session.
///
/// Compare [`Self::base`] with the snapshot you inspected before writing.
/// Dropping the import publishes nothing. If anything else was saved since,
/// the import saves nothing and [`Error::is_conflict`] is true for the error.
/// A no-op returns the original base.
pub struct Import {
    store: Store,
    base: SnapshotId,
    folder: Option<PathBuf>,
}

impl World {
    /// Open a writer on `main` so the caller can check its base before sampling.
    ///
    /// This does not lock the branch. Other programs can save meanwhile, and
    /// the import then returns an error.
    ///
    /// ```no_run
    /// # use grid62::{Level, SnapshotId, World};
    /// # async fn survey(world: &World, expected: &SnapshotId) -> Result<(), Box<dyn std::error::Error>> {
    /// let import = world.begin_import().await?;
    /// if import.base() != expected {
    ///     return Err("survey has changed, inspect it again".into());
    /// }
    /// let bounds = [11.99, 59.995, 12.01, 60.005];
    /// import.write_from("height", bounds, Level::M100, |_, _| Some(42.)).await?;
    /// # Ok(()) }
    /// ```
    pub async fn begin_import(&self) -> Result<Import> {
        let store = self.writer().await?;
        let base = store.session().read().await.snapshot_id().clone();
        Ok(Import {
            store,
            base,
            folder: folder(self.repository()),
        })
    }

    /// Write a WGS 84 source to every zone it touches, including the 5 km overlaps.
    ///
    /// Bounds are `[west, south, east, north]` in degrees. An east longitude
    /// smaller than west crosses the date line. Use the layer's native level.
    /// Each zone samples the source directly at cell centres inside the bounds.
    /// The callback receives longitude and latitude in degrees. Return `None`
    /// to keep a cell unchanged or `Some(f32::NAN)` to clear it.
    ///
    /// The operation uses one commit, or returns its base snapshot for a no-op.
    /// Changes that others save to different chunks meanwhile are kept. If they
    /// change one of the same chunks, nothing is imported and
    /// [`Error::is_conflict`] is true for the error. Run the import again then.
    ///
    /// Split large sources into smaller boxes if their projected rectangles
    /// together exceed 2²⁸ cells. This limit is checked before any sampling.
    pub async fn write_from(
        &self,
        layer: &str,
        bounds: [f64; 4],
        level: Level,
        sample: impl FnMut(f64, f64) -> Option<f32>,
    ) -> Result<SnapshotId> {
        let store = self.writer().await?;
        stage_samples(&store, layer, bounds, level, Some(LIMIT), sample).await?;
        self.commit(&store, &message(layer)).await
    }
}

impl Import {
    /// The snapshot this writer opened, even if `main` has since advanced.
    pub fn base(&self) -> &SnapshotId {
        &self.base
    }

    /// Perform [`World::write_from`] on the session opened by [`World::begin_import`].
    pub async fn write_from(
        self,
        layer: &str,
        bounds: [f64; 4],
        level: Level,
        sample: impl FnMut(f64, f64) -> Option<f32>,
    ) -> Result<SnapshotId> {
        self.write_sampled(layer, bounds, level, Some(LIMIT), sample)
            .await
    }

    pub(crate) async fn write_sampled(
        self,
        layer: &str,
        bounds: [f64; 4],
        level: Level,
        limit: Option<usize>,
        source: impl Source,
    ) -> Result<SnapshotId> {
        stage_samples(&self.store, layer, bounds, level, limit, source).await?;
        commit_alone(self.folder.as_deref(), &self.store, &message(layer)).await
    }
}

// The eager callback has a total work limit. A streaming source opts into
// walking larger extents with exactly the same chunk-sized destination tiles.
pub(crate) async fn stage_samples(
    store: &Store,
    layer: &str,
    bounds: [f64; 4],
    level: Level,
    mut remaining: Option<usize>,
    mut source: impl Source,
) -> Result<()> {
    let span = longitude_span(bounds)?;
    let [west, south, _, north] = bounds;
    let west = wrap(west);
    let mut windows = Vec::new();
    for id in 1..=62 {
        let zone = Zone::new(id)?;
        if let Some(part) = zone.clip([west, south, west + span, north]) {
            let w = Window::project(zone, level, part)?;
            if let Some(limit) = &mut remaining {
                *limit = limit
                    .checked_sub(w.rows() * w.cols())
                    .ok_or(Error::TooLarge)?;
            }
            windows.push(w);
        }
    }

    let geographic =
        Proj::from_proj_string("+proj=longlat +datum=WGS84").map_err(GridError::from)?;
    for w in windows {
        let path = metadata::array_path(store, layer, w).await?;
        let zone = w.zone();
        let projected = zone.projection()?;
        for rows in ranges(w.row(), w.rows()) {
            for cols in ranges(w.col(), w.cols()) {
                let tile =
                    Window::new(zone, level, rows.start, cols.start, rows.len(), cols.len())?;
                let [size, _, x0, _, _, y0] = tile.transform();
                let same_zone = source.zone() == Some(zone);
                let covered = same_zone && tile.covered()?;
                chunks::sample(store, &path, tile, |i| {
                    let x = x0 + (i % tile.cols()) as f64 * size + size / 2.0;
                    let y = y0 - (i / tile.cols()) as f64 * size - size / 2.0;
                    // The source rejects centres outside its own rectangle.
                    if covered {
                        return source.sample_projected(x, y);
                    }
                    let (lon, lat) =
                        transform_xy(&projected, &geographic, x, y).map_err(GridError::from)?;
                    let lon = wrap(lon.to_degrees());
                    let lat = lat.to_degrees();
                    if (south..=north).contains(&lat)
                        && (lon - west).rem_euclid(360.0) <= span
                        && zone.covers(lon, 0.0, lat, lat)
                    {
                        if same_zone {
                            source.sample_projected(x, y)
                        } else {
                            source.sample(lon, lat)
                        }
                    } else {
                        Ok(None)
                    }
                })
                .await?;
            }
        }
    }
    Ok(())
}

pub(crate) fn message(layer: &str) -> String {
    format!("Sample {layer} across zones")
}

// Keep each read and write within one storage chunk.
fn ranges(start: usize, len: usize) -> impl Iterator<Item = Range<usize>> {
    let end = start + len;
    (start / chunks::SIDE..end.div_ceil(chunks::SIDE))
        .map(move |i| start.max(i * chunks::SIDE)..end.min((i + 1) * chunks::SIDE))
}
