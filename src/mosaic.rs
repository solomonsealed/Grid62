//! Read a regular longitude and latitude grid across zone boundaries.

use std::collections::{HashMap, hash_map::Entry};

use proj4rs::{Proj, adaptors::transform_xy};

use crate::{
    Error, GridError, Level, Result, SnapshotId, Window, World, Zone, chunks,
    grid::{longitude_span, wrap},
    metadata,
};

// Group samples within one output tile so scratch space stays independent of image size.
const TILE: usize = 256;

impl World {
    /// Sample the latest snapshot on a regular WGS 84 grid of `[rows, columns]`.
    ///
    /// Bounds are the outer edges `[west, south, east, north]` in degrees.
    /// East less than west crosses the date line. Each output centre selects
    /// the nearest cell at the layer's native `level` in its primary zone.
    /// A missing value stays NaN, even when another zone overlaps the point.
    /// The result runs north to south in row-major order, with at most 2²⁸ cells.
    ///
    /// ```no_run
    /// # use grid62::{World, Level};
    /// # async fn example(world: &World) -> Result<(), grid62::Error> {
    /// // Read across zones 32 and 33 at 12°E.
    /// let bounds = [11.8, 59.95, 12.2, 60.05];
    /// let pixels = world.mosaic("elevation", bounds, Level::M25, [128, 256]).await?;
    /// assert_eq!(pixels.len(), 128 * 256);
    /// # Ok(()) }
    /// ```
    pub async fn mosaic(
        &self,
        layer: &str,
        bounds: [f64; 4],
        level: Level,
        shape: [usize; 2],
    ) -> Result<Vec<f32>> {
        self.mosaic_at(&self.latest().await?, layer, bounds, level, shape)
            .await
    }

    /// Read a [mosaic](Self::mosaic) from one fixed snapshot across all source zones.
    pub async fn mosaic_at(
        &self,
        id: &SnapshotId,
        layer: &str,
        bounds: [f64; 4],
        level: Level,
        [rows, cols]: [usize; 2],
    ) -> Result<Vec<f32>> {
        let [west, south, _, north] = bounds;
        let span = longitude_span(bounds)?;
        if rows == 0 || cols == 0 {
            return Err(GridError::InvalidWindow.into());
        }
        let count = rows
            .checked_mul(cols)
            .filter(|&n| n <= 1 << 28)
            .ok_or(Error::TooLarge)?;
        let dx = span / cols as f64;
        let dy = (north - south) / rows as f64;
        let store = self.reader(id).await?;
        let geographic =
            Proj::from_proj_string("+proj=longlat +datum=WGS84").map_err(GridError::from)?;
        let mut projections = HashMap::new();
        let mut paths = HashMap::new();
        let mut output = Vec::new();

        for top in (0..rows).step_by(TILE) {
            for left in (0..cols).step_by(TILE) {
                let mut groups = HashMap::new();
                for row in top..rows.min(top + TILE) {
                    let lat = north - (row as f64 + 0.5) * dy;
                    for col in left..cols.min(left + TILE) {
                        let lon = wrap(west + (col as f64 + 0.5) * dx);
                        let (zone, r, c) =
                            source_cell(&geographic, &mut projections, level, lon, lat)?;
                        let key = (zone, r / chunks::SIDE, c / chunks::SIDE);
                        groups
                            .entry(key)
                            .or_insert_with(Vec::new)
                            .push((r, c, row * cols + col));
                    }
                }

                // Fetch each touched chunk once per tile, including when thousands
                // of output centres fall in a single source cell.
                for ((zone, _, _), points) in groups {
                    let window = enclosing_window(zone, level, &points)?;
                    let path = match paths.entry(zone) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => {
                            entry.insert(metadata::array_path(&store, layer, window).await?)
                        }
                    };
                    let data = chunks::read(&store, path, window).await?;
                    // Delay the large allocation until the layer and level are valid.
                    if output.is_empty() {
                        output.resize(count, f32::NAN);
                    }
                    for (r, c, index) in points {
                        output[index] =
                            data[(r - window.row()) * window.cols() + (c - window.col())];
                    }
                }
            }
        }
        Ok(output)
    }
}

// For edge-registered pixels the nearest centre is the containing cell.
fn source_cell(
    geographic: &Proj,
    projections: &mut HashMap<Zone, Proj>,
    level: Level,
    lon: f64,
    lat: f64,
) -> Result<(Zone, usize, usize)> {
    let zone = Zone::at(lon, lat)?;
    let projection = match projections.entry(zone) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(zone.projection()?),
    };
    let (x, y) = transform_xy(geographic, projection, lon.to_radians(), lat.to_radians())
        .map_err(GridError::from)?;
    let [size, _, west, _, _, north] = zone.transform(level);
    let row = ((north - y) / size).floor();
    let col = ((x - west) / size).floor();
    let [rows, cols] = zone.shape(level);
    if !(0.0..rows as f64).contains(&row) || !(0.0..cols as f64).contains(&col) {
        return Err(GridError::InvalidPoint.into());
    }
    Ok((zone, row as usize, col as usize))
}

// A sparse mosaic may need just one value per chunk.
fn enclosing_window(zone: Zone, level: Level, points: &[(usize, usize, usize)]) -> Result<Window> {
    let (mut top, mut left, _) = points[0];
    let (mut bottom, mut right) = (top, left);
    for &(row, col, _) in points {
        top = top.min(row);
        left = left.min(col);
        bottom = bottom.max(row);
        right = right.max(col);
    }
    Ok(Window::new(
        zone,
        level,
        top,
        left,
        bottom - top + 1,
        right - left + 1,
    )?)
}
