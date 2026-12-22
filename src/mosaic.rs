//! Sample a geographic or projected output grid across zone boundaries.

use std::{
    collections::{HashMap, hash_map::Entry},
    ops::Range,
};

use icechunk::Store;
use proj4rs::{Proj, adaptors::transform_xy};

use crate::{
    Error, GridError, Level, Overview, Reduction, Result, SnapshotId, World, Zone, chunks,
    grid::{longitude_span, wrap},
    metadata::{self, ArrayPath, Layer},
};

// Group samples within one output tile so scratch space stays independent of image size.
const TILE: usize = 256;

type ChunkKey = (Zone, usize, usize);
// Source row, source column and flat output index, grouped by source chunk.
type Groups = HashMap<ChunkKey, Vec<(usize, usize, usize)>>;

/// Reusable coordinates for one output grid and one source resolution.
///
/// Build once with [`MosaicGrid::plan`]. A plan stores cell addresses and
/// geographic centres only. Each [`World::mosaic_from_plan_at`] or
/// [`World::mosaic_overview_from_plan_at`] call opens its own snapshot and
/// validates the layer and arrays there.
#[derive(Debug)]
pub struct MosaicPlan {
    level: Level,
    centres: Vec<(f64, f64)>,
    groups: Groups,
}

impl MosaicPlan {
    /// Maximum number of output centres retained by a single plan.
    pub const MAX_CELLS: usize = 65_536;

    /// Output centres in row-major order as (longitude, latitude) in degrees.
    /// Longitudes wrap into `[-180, 180)`.
    pub fn centres(&self) -> &[(f64, f64)] {
        &self.centres
    }
}

/// The shape, coordinate system and affine transform of a mosaic.
///
/// Pass this grid to [`World::mosaic_on_at`] for native cells or
/// [`World::mosaic_overview_on_at`] for a stored overview. The grid defines
/// the output spacing independently of the source [`Level`].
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

    /// Divide WGS 84 bounds into `[rows, columns]` of equal size in degrees.
    ///
    /// Bounds are the outer edges `[west, south, east, north]`. East less
    /// than west crosses the date line. [`World::mosaic_at`] samples this grid.
    ///
    /// ```
    /// use grid62::MosaicGrid;
    ///
    /// let grid = MosaicGrid::geographic([179., 50., -179., 51.], [2, 4])?;
    /// assert_eq!(grid.epsg(), 4326);
    /// assert_eq!(grid.transform(), [0.5, 0., 179., 0., -0.5, 51.]);
    /// # Ok::<(), grid62::Error>(())
    /// ```
    pub fn geographic(bounds: [f64; 4], shape: [usize; 2]) -> Result<Self> {
        let [west, south, _, north] = bounds;
        let span = longitude_span(bounds)?;
        check_shape(shape)?;
        let [rows, cols] = shape;
        let dx = span / cols as f64;
        let dy = (north - south) / rows as f64;
        // longitude_span checked the original edges before rounding to steps.
        Ok(Self {
            epsg: 4326,
            transform: [dx, 0.0, west, 0.0, -dy, north],
            shape,
            projection: None,
        })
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

    /// Project the output centres once for repeated reads at `level`.
    ///
    /// Plans are limited to 65,536 cells to bound retained coordinates.
    /// For larger grids, [`World::mosaic_on_at`] streams the addressing work
    /// one tile at a time.
    pub fn plan(&self, level: Level) -> Result<MosaicPlan> {
        let [rows, cols] = self.shape;
        if rows * cols > MosaicPlan::MAX_CELLS {
            return Err(Error::TooLarge);
        }
        let mut centres = Vec::with_capacity(rows * cols);
        let groups = Mapping::new(self, level)?.groups(0..rows, 0..cols, |p| centres.push(p))?;
        Ok(MosaicPlan {
            level,
            centres,
            groups,
        })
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
        shape: [usize; 2],
    ) -> Result<Vec<f32>> {
        let grid = MosaicGrid::geographic(bounds, shape)?;
        self.mosaic_on_at(id, layer, level, &grid).await
    }

    /// Sample the latest snapshot at the centres of an affine output grid.
    ///
    /// Each centre selects the nearest cell at the layer's native `level` in
    /// the primary source zone. The result is row-major and missing cells
    /// remain NaN. A centre that cannot be projected fails the whole read.
    ///
    /// Requests up to 16 source chunks at a time and decodes them one by one.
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
        let store = self.reader(id).await?;
        let layer = metadata::native_layer(&store, layer, level).await?;
        let mut read = MosaicRead::new(&store, &layer, level, None);
        read.gather_grid(Mapping::new(grid, level)?).await?;
        Ok(read.output)
    }

    /// Sample a stored overview at the centres of an affine output grid.
    ///
    /// Addresses work as in [`mosaic_on_at`](Self::mosaic_on_at), with the
    /// nearest cell of the overview in the primary zone of each centre. Use
    /// [`XyzTile::overview_level`](crate::XyzTile::overview_level) to choose
    /// the level for a map tile.
    ///
    /// Native edits leave stored overviews unchanged, so compare
    /// [`Overview::source`] with the snapshot that the output should show.
    /// All sampled zones must record the same source and reduction, otherwise
    /// this returns [`Error::Incompatible`]. The native level, and any level
    /// without a stored overview, returns [`Error::NoLevel`].
    ///
    /// ```
    /// # use grid62::{Level, Reduction, World, XyzTile, icechunk::{self, Repository}};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let storage = icechunk::new_in_memory_storage().await?;
    /// # let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    /// # let world = World::create(repo).await?;
    /// # world.create_layer("elevation", Level::M100, "m").await?;
    /// # let bounds = [-123.0, 47.0, -121.0, 48.0];
    /// # let survey = world.write_from("elevation", bounds, Level::M100, |_, _| Some(9.)).await?;
    /// let id = world.rebuild_overviews("elevation", Reduction::Mean).await?;
    /// let tile = XyzTile::new(7, 20, 44)?;
    /// if let Some(level) = tile.overview_level(Level::M100) {
    ///     let view = world
    ///         .mosaic_overview_on_at(&id, "elevation", level, &tile.grid()?)
    ///         .await?;
    ///     assert_eq!(level, Level::M500);
    ///     assert_eq!(view.source, survey);
    ///     assert_eq!(view.values.len(), 256 * 256);
    /// #   assert!(view.values.contains(&9.));
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn mosaic_overview_on_at(
        &self,
        id: &SnapshotId,
        layer: &str,
        level: Level,
        grid: &MosaicGrid,
    ) -> Result<Overview> {
        let mapping = Mapping::new(grid, level)?;
        let (lon, lat) = grid.centre(&mapping.geographic, 0, 0)?;
        let store = self.reader(id).await?;
        let layer = metadata::layer(&store, layer).await?;
        let (source, reduction) = layer.provenance(&store, Zone::at(lon, lat)?, level).await?;
        let mut read = MosaicRead::new(&store, &layer, level, Some((&source, reduction)));
        read.gather_grid(mapping).await?;
        let values = read.output;
        Ok(Overview {
            source,
            reduction,
            values,
        })
    }

    /// Sample one snapshot at the addresses in a [`MosaicPlan`].
    ///
    /// The layer must have the resolution used when building the plan.
    /// Results follow [`MosaicPlan::centres`] in row-major order. Missing
    /// values are NaN. No decoded data are shared between calls.
    ///
    /// ```no_run
    /// # use grid62::{Level, MosaicGrid, SnapshotId, World};
    /// # async fn compare(world: &World, before: &SnapshotId, after: &SnapshotId) -> Result<(), grid62::Error> {
    /// let grid = MosaicGrid::new(32632, [10., 0., 500000., 0., -10., 100.], [10, 10])?;
    /// let plan = grid.plan(Level::M10)?;
    /// let a = world.mosaic_from_plan_at(before, "height", &plan).await?;
    /// let b = world.mosaic_from_plan_at(after, "height", &plan).await?;
    /// # Ok(()) }
    /// ```
    pub async fn mosaic_from_plan_at(
        &self,
        id: &SnapshotId,
        layer: &str,
        plan: &MosaicPlan,
    ) -> Result<Vec<f32>> {
        let store = self.reader(id).await?;
        let layer = metadata::native_layer(&store, layer, plan.level).await?;
        let mut read = MosaicRead::new(&store, &layer, plan.level, None);
        read.gather(&plan.groups, plan.centres.len()).await?;
        Ok(read.output)
    }

    /// Sample a stored overview at the addresses in a [`MosaicPlan`].
    ///
    /// Build the plan at the level of the overview. The result and the checks
    /// match [`mosaic_overview_on_at`](Self::mosaic_overview_on_at).
    pub async fn mosaic_overview_from_plan_at(
        &self,
        id: &SnapshotId,
        layer: &str,
        plan: &MosaicPlan,
    ) -> Result<Overview> {
        let (lon, lat) = plan.centres[0];
        let store = self.reader(id).await?;
        let layer = metadata::layer(&store, layer).await?;
        let (source, reduction) = layer
            .provenance(&store, Zone::at(lon, lat)?, plan.level)
            .await?;
        let mut read = MosaicRead::new(&store, &layer, plan.level, Some((&source, reduction)));
        read.gather(&plan.groups, plan.centres.len()).await?;
        let values = read.output;
        Ok(Overview {
            source,
            reduction,
            values,
        })
    }
}

// Share projection setup across the tiles of a normal read. A small reusable
// plan runs this same loop once for its entire extent.
struct Mapping<'a> {
    grid: &'a MosaicGrid,
    level: Level,
    geographic: Proj,
    projections: HashMap<Zone, Proj>,
}

impl<'a> Mapping<'a> {
    fn new(grid: &'a MosaicGrid, level: Level) -> Result<Self> {
        Ok(Self {
            grid,
            level,
            geographic: Proj::from_proj_string("+proj=longlat +datum=WGS84")
                .map_err(GridError::from)?,
            projections: HashMap::new(),
        })
    }

    fn groups(
        &mut self,
        rows: Range<usize>,
        cols: Range<usize>,
        mut centre: impl FnMut((f64, f64)),
    ) -> Result<Groups> {
        let mut groups = Groups::new();
        let width = self.grid.shape()[1];
        for row in rows {
            for col in cols.clone() {
                let (lon, lat) = self.grid.centre(&self.geographic, row, col)?;
                let (zone, r, c) = source_cell(
                    &self.geographic,
                    &mut self.projections,
                    self.level,
                    lon,
                    lat,
                )?;
                centre((lon, lat));
                let key = (zone, r / chunks::SIDE, c / chunks::SIDE);
                groups
                    .entry(key)
                    .or_default()
                    .push((r, c, row * width + col));
            }
        }
        Ok(groups)
    }
}

// Array checks and the one-chunk reader belong to this snapshot alone.
struct MosaicRead<'a> {
    store: &'a Store,
    layer: &'a Layer<'a>,
    level: Level,
    // Every zone of an overview must record this. Native cells have none.
    provenance: Option<(&'a SnapshotId, Reduction)>,
    paths: HashMap<Zone, ArrayPath>,
    reader: chunks::PointReader<'a>,
    last: Option<ChunkKey>,
    output: Vec<f32>,
}

impl<'a> MosaicRead<'a> {
    fn new(
        store: &'a Store,
        layer: &'a Layer<'a>,
        level: Level,
        provenance: Option<(&'a SnapshotId, Reduction)>,
    ) -> Self {
        Self {
            store,
            layer,
            level,
            provenance,
            paths: HashMap::new(),
            reader: chunks::PointReader::new(store),
            last: None,
            output: Vec::new(),
        }
    }

    async fn gather_grid(&mut self, mut mapping: Mapping<'_>) -> Result<()> {
        let [rows, cols] = mapping.grid.shape();
        for top in (0..rows).step_by(TILE) {
            for left in (0..cols).step_by(TILE) {
                let groups = mapping.groups(
                    top..rows.min(top + TILE),
                    left..cols.min(left + TILE),
                    |_| {},
                )?;
                self.gather(&groups, rows * cols).await?;
            }
        }
        Ok(())
    }

    // The output holds `count` cells across all calls.
    async fn gather(&mut self, groups: &Groups, count: usize) -> Result<()> {
        // Visit a cached chunk first, then the rest in storage order. This
        // borrows the groups because a plan is reused for other snapshots.
        let last = self.last;
        let mut order: Vec<_> = groups.iter().collect();
        order.sort_unstable_by_key(|&(&key, _)| {
            let (zone, row, col) = key;
            (Some(key) != last, zone.id(), row, col)
        });
        self.last = order.last().map(|(key, _)| **key);
        // Check every array before requesting any of its chunks.
        for &(&(zone, ..), _) in &order {
            if let Entry::Vacant(entry) = self.paths.entry(zone) {
                if let Some(expected) = self.provenance {
                    self.layer
                        .check_provenance(self.store, zone, self.level, expected)
                        .await?;
                }
                entry.insert(self.layer.array(self.store, zone, self.level).await?);
            }
        }
        // Delay the large allocation until the arrays are valid.
        if self.output.is_empty() {
            self.output.resize(count, f32::NAN);
        }
        let points: Vec<_> = order
            .into_iter()
            .map(|(&(zone, row, col), cells)| chunks::Points {
                array: &self.paths[&zone],
                row,
                col,
                cells,
            })
            .collect();
        self.reader.gather(&points, &mut self.output).await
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
