//! Sample a geographic or projected output grid across zone boundaries.

use std::{
    collections::{HashMap, hash_map::Entry},
    ops::Range,
};

use icechunk::Store;
use proj4rs::{Proj, adaptors::transform_xy};

use crate::{
    Error, GridError, Level, Reduction, Result, SnapshotId, Zone, chunks,
    grid::{longitude_span, wrap},
    metadata::{ArrayPath, Layer},
};

// Group samples within one output tile so scratch space stays independent of image size.
const TILE: usize = 256;

type ChunkKey = (Zone, usize, usize);
// Source row, source column and flat output index, grouped by source chunk.
type Groups = HashMap<ChunkKey, Vec<(usize, usize, usize)>>;

/// Reusable coordinates for one output grid and one source resolution.
///
/// Build once with [`MosaicGrid::plan`], or with [`MosaicGrid::plan_part`] for
/// one part of a larger grid. A plan stores cell addresses and geographic
/// centres only, so one plan works for any number of snapshots.
/// [`View::sample`](crate::View::sample) and
/// [`View::sample_overview`](crate::View::sample_overview) validate the layer
/// and arrays of their own snapshot.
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
/// Pass this grid to [`View::sample`](crate::View::sample) for native cells or
/// [`View::sample_overview`](crate::View::sample_overview) for a stored
/// overview. The grid defines the output spacing independently of the source
/// [`Level`].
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
    /// than west crosses the date line.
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
    /// For larger grids, plan [one part](Self::plan_part) at a time or pass the
    /// grid itself to [`View::sample`](crate::View::sample). It streams the
    /// addressing work one tile at a time.
    pub fn plan(&self, level: Level) -> Result<MosaicPlan> {
        let [rows, cols] = self.shape;
        self.plan_part(level, 0..rows, 0..cols)
    }

    /// Project the output centres of some rows and columns of this grid.
    ///
    /// Read a grid of any size part by part to compare snapshots with little
    /// memory. The centres are exactly those of the whole grid. A smaller grid
    /// with its own corner can round them differently, and a centre on the edge
    /// between two cells then selects the other one.
    ///
    /// A part is limited to [`MosaicPlan::MAX_CELLS`] like every plan. One that
    /// is empty or reaches beyond the grid returns [`GridError::InvalidWindow`].
    ///
    /// ```
    /// use grid62::{Level, MosaicGrid};
    ///
    /// let grid = MosaicGrid::new(32632, [1., 0., 5e5, 0., -1., 6e6], [1000, 1000])?;
    /// let part = grid.plan_part(Level::M1, 64..128, 0..1000)?;
    /// assert_eq!(part.centres().len(), 64_000);
    /// # Ok::<(), grid62::Error>(())
    /// ```
    pub fn plan_part(
        &self,
        level: Level,
        rows: Range<usize>,
        cols: Range<usize>,
    ) -> Result<MosaicPlan> {
        let [height, width] = self.shape;
        if rows.is_empty() || cols.is_empty() || rows.end > height || cols.end > width {
            return Err(GridError::InvalidWindow.into());
        }
        let count = rows.len() * cols.len();
        if count > MosaicPlan::MAX_CELLS {
            return Err(Error::TooLarge);
        }
        let mut centres = Vec::with_capacity(count);
        let groups = Mapping::new(self, level)?.groups(rows, cols, |_, _, centre| {
            centres.push(centre);
            centres.len() - 1
        })?;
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

/// Where to sample: a [`MosaicGrid`] or a [`MosaicPlan`].
///
/// [`View::sample`](crate::View::sample) and
/// [`View::sample_overview`](crate::View::sample_overview) accept a reference
/// to either one.
#[derive(Clone, Copy, Debug)]
pub struct Centres<'a>(Source<'a>);

#[derive(Clone, Copy, Debug)]
enum Source<'a> {
    Grid(&'a MosaicGrid),
    Plan(&'a MosaicPlan),
}

impl<'a> From<&'a MosaicGrid> for Centres<'a> {
    fn from(grid: &'a MosaicGrid) -> Self {
        Self(Source::Grid(grid))
    }
}

impl<'a> From<&'a MosaicPlan> for Centres<'a> {
    fn from(plan: &'a MosaicPlan) -> Self {
        Self(Source::Plan(plan))
    }
}

impl Centres<'_> {
    /// The level that a plan is limited to. A grid works with all of them.
    pub(crate) fn level(self) -> Option<Level> {
        match self.0 {
            Source::Grid(_) => None,
            Source::Plan(plan) => Some(plan.level),
        }
    }

    pub(crate) fn first_zone(self) -> Result<Zone> {
        let (lon, lat) = match self.0 {
            Source::Grid(grid) => grid.centre(&geographic()?, 0, 0)?,
            Source::Plan(plan) => plan.centres[0],
        };
        Ok(Zone::at(lon, lat)?)
    }
}

/// Sample one level of a layer. All zones of an overview must record `provenance`.
pub(crate) async fn sample(
    store: &Store,
    layer: &Layer<'_>,
    level: Level,
    provenance: Option<(&SnapshotId, Reduction)>,
    centres: Centres<'_>,
) -> Result<Vec<f32>> {
    let mut read = MosaicRead::new(store, layer, level, provenance);
    match centres.0 {
        Source::Grid(grid) => read.gather_grid(Mapping::new(grid, level)?).await?,
        Source::Plan(plan) => read.gather(&plan.groups, plan.centres.len()).await?,
    }
    Ok(read.output)
}

fn geographic() -> Result<Proj> {
    Ok(Proj::from_proj_string("+proj=longlat +datum=WGS84").map_err(GridError::from)?)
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
            geographic: geographic()?,
            projections: HashMap::new(),
        })
    }

    // `index` gets the row, column and centre of each cell in row-major order
    // and returns its place in the output.
    fn groups(
        &mut self,
        rows: Range<usize>,
        cols: Range<usize>,
        mut index: impl FnMut(usize, usize, (f64, f64)) -> usize,
    ) -> Result<Groups> {
        let mut groups = Groups::new();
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
                let key = (zone, r / chunks::SIDE, c / chunks::SIDE);
                let cell = (r, c, index(row, col, (lon, lat)));
                groups.entry(key).or_default().push(cell);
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
                    |row, col, _| row * cols + col,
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
    /// As in [`View::sample`](crate::View::sample), longitude wraps at the date line and the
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
