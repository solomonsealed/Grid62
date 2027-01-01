//! Sample a geographic source into each participating projection in one session.

use std::sync::Arc;

use icechunk::Store;
use proj4rs::{Proj, adaptors::transform_xy};

use crate::{
    Error, GridError, Level, Result, SnapshotId, Window, World, Zone, chunks,
    commit::{Shared, commit_alone},
    grid::{longitude_span, wrap},
    lines::{Blocks, Lines, corners},
    metadata,
};

// Candidate cells of one eager import.
pub(crate) const LIMIT: usize = 1 << 28;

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

    /// Rows and columns of a source that is a raster.
    fn shape(&self) -> Option<[u32; 2]> {
        None
    }

    /// Row and column of a point in such a raster, with fractions of a pixel. They can lie
    /// outside of it. Take longitude and latitude in degrees.
    fn locate(&self, _lon: f64, _lat: f64) -> Option<[f64; 2]> {
        None
    }

    /// Take the row and column of a pixel in such a raster.
    fn sample_pixel(&mut self, _pixel: [u32; 2]) -> Result<Option<f32>> {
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
/// Dropping the import before its commit begins publishes nothing. If anything
/// else was saved since, the import saves nothing and [`Error::is_conflict`]
/// is true for the error. A no-op returns the original base.
pub struct Import {
    shared: Arc<Shared>,
    store: Store,
    base: SnapshotId,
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
            shared: self.0.clone(),
            store,
            base,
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
        commit_alone(&self.shared, &self.store, &message(layer)).await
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
        let same_zone = source.zone() == Some(zone);
        chunks::sample(store, &path, w, |cells| {
            let tile = cells.window;
            let [size, _, x0, _, _, y0] = tile.transform();
            let covered = same_zone && tile.covered()?;
            let unproject = |x, y| -> Result<(f64, f64)> {
                count!(projections);
                let (lon, lat) =
                    transform_xy(&projected, &geographic, x, y).map_err(GridError::from)?;
                Ok((wrap(lon.to_degrees()), lat.to_degrees()))
            };
            let pixels = match source.shape() {
                Some(shape) if !same_zone => pixels(tile, shape, |x, y| {
                    let (lon, lat) = unproject(x, y).ok()?;
                    let [row, col] = source.locate(lon, lat)?;
                    Some([lon, row, col])
                })?,
                _ => Vec::new(),
            };
            cells.fill(|i| {
                match pixels.get(i) {
                    None | Some(&UNKNOWN) => {}
                    Some(&OUTSIDE) => return Ok(None),
                    Some(&pixel) => return source.sample_pixel(pixel),
                }
                let x = x0 + (i % tile.cols()) as f64 * size + size / 2.0;
                let y = y0 - (i / tile.cols()) as f64 * size - size / 2.0;
                // The source rejects centres outside its own rectangle.
                if covered {
                    return source.sample_projected(x, y);
                }
                let (lon, lat) = unproject(x, y)?;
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
        })
        .await?;
    }
    Ok(())
}

// A raster has fewer rows than this, so these stand for no pixel.
const OUTSIDE: [u32; 2] = [u32::MAX, 0];
const UNKNOWN: [u32; 2] = [u32::MAX, 1];

// Find the pixels of a raster that hold the centres of a tile, by straight lines through
// small blocks of it. `locate` returns longitude, row and column of a projected point.
// Centres close to the edge of a pixel stay unknown.
fn pixels(
    tile: Window,
    shape: [u32; 2],
    mut locate: impl FnMut(f64, f64) -> Option<[f64; 3]>,
) -> Result<Vec<[u32; 2]>> {
    let covered = tile.covered()?;
    let mut pixels = vec![UNKNOWN; tile.rows() * tile.cols()];
    let mut blocks = Blocks::new(0..tile.rows(), 0..tile.cols());
    let mut follow = |rows: &_, cols: &_| {
        let block = tile.block(rows, cols);
        // Cells beyond the overlap of a zone take no value.
        if !covered && !block.covered().ok()? {
            return None;
        }
        lines(block, &mut locate)
    };
    while let Some((rows, cols, lines)) = blocks.next(&mut follow, |lines| lines.margin) {
        let Some(lines) = lines else { continue };
        let [down, right] = [&rows, &cols].map(|range| 1. / (range.len() - 1) as f64);
        for (i, row) in rows.enumerate() {
            let line = &mut pixels[row * tile.cols()..][cols.clone()];
            for (j, pixel) in line.iter_mut().enumerate() {
                let place = lines.place(i as f64 * down, j as f64 * right);
                let outside = |n: usize| {
                    place[n] < -lines.margin || place[n] > f64::from(shape[n]) + lines.margin
                };
                if outside(0) || outside(1) {
                    *pixel = OUTSIDE;
                } else if let Some(cell) = lines.cell(place) {
                    *pixel = cell;
                }
            }
        }
    }
    Ok(pixels)
}

// Lines through a block, or None if they cannot follow it.
fn lines(block: Window, mut locate: impl FnMut(f64, f64) -> Option<[f64; 3]>) -> Option<Lines> {
    if block.rows() == 1 || block.cols() == 1 {
        return None;
    }
    let [size, _, west, _, _, north] = block.transform();
    let [height, width] = [block.rows(), block.cols()].map(|count| (count - 1) as f64 * size);
    let (x, y) = (west + size / 2.0, north - size / 2.0);
    let (corners, off) = corners(|v, u| locate(x + u * width, y - v * height))?;
    // Longitude jumps at the date line. The corners decide for the whole block.
    let limit = 180.0 - off[0];
    if corners
        .as_flattened()
        .iter()
        .any(|place| place[0].abs() >= limit)
    {
        return None;
    }
    let corners = corners.map(|line| line.map(|[_, row, col]| [row, col]));
    // Rounding, and iterations that stop early, move a centre by less than 10 µm. The
    // steepest side of the block tells how much of a pixel that is.
    let [[a, b], [c, d]] = corners;
    let steepest = |n: usize| {
        let down = (c[n] - a[n]).abs().max((d[n] - b[n]).abs()) / height;
        let right = (b[n] - a[n]).abs().max((d[n] - c[n]).abs()) / width;
        down + right
    };
    let margin = (off[1] + 1e-5 * steepest(0)).max(off[2] + 1e-5 * steepest(1));
    Some(Lines { corners, margin })
}

pub(crate) fn message(layer: &str) -> String {
    format!("Sample {layer} across zones")
}
