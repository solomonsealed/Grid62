//! Sample a geographic or projected output grid across zone boundaries.

use std::collections::{HashMap, hash_map::Entry};

use proj4rs::{Proj, adaptors::transform_xy};

use crate::{
    Error, GridError, Level, Result, SnapshotId, World, Zone, chunks,
    grid::{longitude_span, wrap},
    metadata, pyramid,
};

// Group samples within one output tile so scratch space stays independent of image size.
const TILE: usize = 256;

/// The shape, coordinate system and affine transform of a mosaic.
///
/// Pass this grid to [`World::mosaic_on`] or [`World::mosaic_on_at`].
/// The grid defines the output spacing independently of the source [`Level`].
#[derive(Clone, Debug)]
pub struct MosaicGrid {
    epsg: u32,
    transform: [f64; 6],
    shape: [usize; 2],
    projection: Option<Proj>,
}

impl MosaicGrid {
    /// Define a nonempty grid of `[rows, columns]` with at most 2²⁸ cells.
    ///
    /// The affine coefficients `[a, b, c, d, e, f]` map pixel corners to
    /// `x = a * column + b * row + c` and `y = d * column + e * row + f`.
    /// The outer corner of the first pixel is `(c, f)`. Sampling adds 0.5 to
    /// both indices. Rotation and shear are supported. All coordinates must
    /// be finite and the two pixel axes must be linearly independent.
    ///
    /// - EPSG:4326 uses longitude and latitude in degrees, in that order.
    ///   Longitudes can cross 180° and latitudes must stay within ±90°.
    /// - EPSG:3857 (Web Mercator), 32601–32660 and 32701–32760 (UTM), and
    ///   5041 and 5042 (UPS) use easting and northing in metres. Southern
    ///   UTM codes include the standard 10,000,000 m false northing.
    pub fn new(epsg: u32, transform: [f64; 6], shape: [usize; 2]) -> Result<Self> {
        check_shape(shape)?;
        let projection = match epsg {
            4326 => None,
            3857 => Some(
                Proj::from_proj_string("+proj=webmerc +datum=WGS84").map_err(GridError::from)?,
            ),
            32601..=32660 => Some(Zone::new((epsg - 32600) as u8)?.projection()?),
            32701..=32760 => Some(
                Proj::from_proj_string(&format!(
                    "+proj=utm +zone={} +south +datum=WGS84",
                    epsg - 32700
                ))
                .map_err(GridError::from)?,
            ),
            5041 => Some(Zone::new(61)?.projection()?),
            5042 => Some(Zone::new(62)?.projection()?),
            _ => return Err(GridError::UnsupportedCrs(epsg).into()),
        };
        let [a, b, _, d, e, _] = transform;
        let det = a * e - b * d;
        if det == 0.0 || !det.is_finite() {
            return Err(GridError::InvalidTransform.into());
        }
        let grid = Self {
            epsg,
            transform,
            shape,
            projection,
        };
        // The extrema of either affine coordinate occur at outer corners.
        for row in [0, shape[0]] {
            for col in [0, shape[1]] {
                let (x, y) = grid.xy(col as f64, row as f64);
                if !x.is_finite()
                    || !y.is_finite()
                    || (epsg == 4326 && !(-90.0..=90.0).contains(&y))
                {
                    return Err(GridError::InvalidTransform.into());
                }
            }
        }
        Ok(grid)
    }

    /// EPSG code of the output coordinate system.
    pub fn epsg(&self) -> u32 {
        self.epsg
    }

    /// Affine coefficients for pixel corners, in the order used by [`Self::new`].
    pub fn transform(&self) -> [f64; 6] {
        self.transform
    }

    /// Output dimensions in `[rows, columns]` order.
    pub fn shape(&self) -> [usize; 2] {
        self.shape
    }

    fn xy(&self, col: f64, row: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.transform;
        (a * col + b * row + c, d * col + e * row + f)
    }

    fn centre(&self, geographic: &Proj, row: usize, col: usize) -> Result<(f64, f64)> {
        let (x, y) = self.xy(col as f64 + 0.5, row as f64 + 0.5);
        let Some(projection) = &self.projection else {
            return Ok((wrap(x), y));
        };
        let (lon, lat) = transform_xy(projection, geographic, x, y).map_err(GridError::from)?;
        let (lon, lat) = (lon.to_degrees(), lat.to_degrees());
        if !lon.is_finite() || !(-90.0..=90.0).contains(&lat) {
            return Err(GridError::InvalidPoint.into());
        }
        Ok((wrap(lon), lat))
    }
}

fn check_shape([rows, cols]: [usize; 2]) -> Result<()> {
    if rows == 0 || cols == 0 {
        return Err(GridError::InvalidWindow.into());
    }
    if rows.checked_mul(cols).is_none_or(|n| n > 1 << 28) {
        return Err(Error::TooLarge);
    }
    Ok(())
}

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
        check_shape([rows, cols])?;
        let dx = span / cols as f64;
        let dy = (north - south) / rows as f64;
        // longitude_span checked the original edges before rounding to steps.
        let grid = MosaicGrid {
            epsg: 4326,
            transform: [dx, 0.0, west, 0.0, -dy, north],
            shape: [rows, cols],
            projection: None,
        };
        self.mosaic_on_at(id, layer, level, &grid).await
    }

    /// Sample the latest snapshot at the centres of an affine output grid.
    ///
    /// Each centre selects the nearest cell at the layer's native `level` in
    /// the primary source zone. The result is row-major and missing cells
    /// remain NaN. A centre that cannot be projected fails the whole read.
    ///
    /// ```no_run
    /// # use grid62::{Level, MosaicGrid, World};
    /// # async fn example(world: &World) -> Result<(), grid62::Error> {
    /// // A north-up Web Mercator grid spanning the prime meridian.
    /// let grid = MosaicGrid::new(3857, [100., 0., -6400., 0., -100., 3200.], [64, 128])?;
    /// let values = world.mosaic_on("elevation", Level::M50, &grid).await?;
    /// assert_eq!(values.len(), 64 * 128);
    /// # Ok(()) }
    /// ```
    pub async fn mosaic_on(
        &self,
        layer: &str,
        level: Level,
        grid: &MosaicGrid,
    ) -> Result<Vec<f32>> {
        self.mosaic_on_at(&self.latest().await?, layer, level, grid)
            .await
    }

    /// Read a [projected or geographic mosaic](Self::mosaic_on) from a fixed snapshot.
    pub async fn mosaic_on_at(
        &self,
        id: &SnapshotId,
        layer: &str,
        level: Level,
        grid: &MosaicGrid,
    ) -> Result<Vec<f32>> {
        let [rows, cols] = grid.shape();
        let count = rows * cols;
        let store = self.reader(id).await?;
        let geographic =
            Proj::from_proj_string("+proj=longlat +datum=WGS84").map_err(GridError::from)?;
        let mut projections = HashMap::new();
        let mut paths = HashMap::new();
        let mut output = Vec::new();
        let mut reader = chunks::PointReader::new(&store);
        let mut last = None;

        for top in (0..rows).step_by(TILE) {
            for left in (0..cols).step_by(TILE) {
                let mut groups = HashMap::new();
                for row in top..rows.min(top + TILE) {
                    for col in left..cols.min(left + TILE) {
                        let (lon, lat) = grid.centre(&geographic, row, col)?;
                        let (zone, r, c) =
                            source_cell(&geographic, &mut projections, level, lon, lat)?;
                        let key = (zone, r / chunks::SIDE, c / chunks::SIDE);
                        groups
                            .entry(key)
                            .or_insert_with(Vec::new)
                            .push((r, c, row * cols + col));
                    }
                }

                // Use the previous tile's last chunk before any other group can
                // evict it. The reader checks the full array and chunk key.
                let first = last.and_then(|key| groups.remove(&key).map(|points| (key, points)));
                for (key @ (zone, row, col), points) in first.into_iter().chain(groups) {
                    let path = match paths.entry(zone) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => {
                            let window = pyramid::tile(zone, level, row, col)?;
                            entry.insert(metadata::array_path(&store, layer, window).await?)
                        }
                    };
                    // Delay the large allocation until the layer and level are valid.
                    if output.is_empty() {
                        output.resize(count, f32::NAN);
                    }
                    reader.gather(path, row, col, &points, &mut output).await?;
                    last = Some(key);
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
) -> std::result::Result<(Zone, usize, usize), GridError> {
    let zone = Zone::at(lon, lat)?;
    let projection = match projections.entry(zone) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(zone.projection()?),
    };
    let (x, y) = transform_xy(geographic, projection, lon.to_radians(), lat.to_radians())?;
    let [size, _, west, _, _, north] = zone.transform(level);
    let row = ((north - y) / size).floor();
    let col = ((x - west) / size).floor();
    let [rows, cols] = zone.shape(level);
    if !(0.0..rows as f64).contains(&row) || !(0.0..cols as f64).contains(&col) {
        return Err(GridError::InvalidPoint);
    }
    Ok((zone, row as usize, col as usize))
}

impl crate::Window {
    /// Select the single native cell containing a WGS 84 point in degrees.
    ///
    /// As in [`World::mosaic_on_at`], longitude wraps at the date line and the
    /// primary zone owns an overlap. Reuse this window for snapshots and
    /// layers at the same resolution.
    ///
    /// ```
    /// # use grid62::{Level, Window};
    /// let cell = Window::at_point(9.00005, 0.0005, Level::M10)?;
    /// assert_eq!((cell.row(), cell.col()), (939_994, 40_000));
    /// # Ok::<(), grid62::GridError>(())
    /// ```
    pub fn at_point(lon: f64, lat: f64, level: Level) -> std::result::Result<Self, GridError> {
        let geographic = Proj::from_proj_string("+proj=longlat +datum=WGS84")?;
        let (zone, row, col) =
            source_cell(&geographic, &mut HashMap::new(), level, wrap(lon), lat)?;
        Self::new(zone, level, row, col, 1, 1)
    }
}
