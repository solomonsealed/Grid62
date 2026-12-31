//! Sample a geographic or projected output grid across zone boundaries.

use std::{
    array,
    collections::{HashMap, hash_map::Entry},
    ops::Range,
};

use icechunk::Store;
use proj4rs::{Proj, adaptors::transform_xy};

use crate::{
    Error, GridError, Level, Reduction, Result, SnapshotId, Zone,
    chunks::{PointReader, Points},
    grid::{longitude_span, wrap},
    metadata::{ArrayPath, Layer},
};

// Most output cells to address and read at a time, so that scratch space stays
// independent of image size.
const PART: usize = 1 << 20;
// Decoded chunks to keep from one part for the next.
const KEPT: usize = 16;
// Fewer output cells than this are projected one by one.
const BLOCK: usize = 256;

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
    points: Points,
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
    /// grid itself to [`View::sample`](crate::View::sample). It addresses up to
    /// 2²⁰ cells at a time.
    pub fn plan(&self, level: Level) -> Result<MosaicPlan> {
        let [rows, cols] = self.shape;
        self.plan_part(level, 0..rows, 0..cols)
    }

    /// Project the output centres of some rows and columns of this grid.
    ///
    /// Read a large grid part by part to compare snapshots with little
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
        let mut mapping = Mapping::new(self, level)?;
        mapping.centres.reserve_exact(count);
        for row in rows.clone() {
            for col in cols.clone() {
                let centre = self.centre(&mapping.geographic, row, col)?;
                mapping.centres.push(centre);
            }
        }
        let (top, left, width) = (rows.start, cols.start, cols.len());
        let points = mapping.points(rows, cols, |row, col| (row - top) * width + col - left)?;
        Ok(MosaicPlan {
            level,
            centres: mapping.centres,
            points,
        })
    }

    fn xy(&self, col: f64, row: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.transform;
        (a * col + b * row + c, d * col + e * row + f)
    }

    fn centre(&self, geographic: &Proj, row: usize, col: usize) -> Result<(f64, f64)> {
        self.place(geographic, row as f64 + 0.5, col as f64 + 0.5)
    }

    // Longitude and latitude of any place on the grid, counted in output cells.
    fn place(&self, geographic: &Proj, row: f64, col: f64) -> Result<(f64, f64)> {
        let (x, y) = self.xy(col, row);
        let Some(projection) = &self.projection else {
            return Ok((wrap(x), y));
        };
        count!(projections);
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
        Source::Plan(plan) => read.gather(&plan.points, plan.centres.len()).await?,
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

// Share projection setup across the parts of a normal read. A small reusable
// plan runs this same loop once for its entire extent.
struct Mapping<'a> {
    grid: &'a MosaicGrid,
    level: Level,
    geographic: Proj,
    projections: HashMap<Zone, Proj>,
    // The centres of a plan by output index. A read has none and projects those it needs.
    centres: Vec<(f64, f64)>,
}

impl<'a> Mapping<'a> {
    fn new(grid: &'a MosaicGrid, level: Level) -> Result<Self> {
        Ok(Self {
            grid,
            level,
            geographic: geographic()?,
            projections: HashMap::new(),
            centres: Vec::new(),
        })
    }

    // Find the source cells of some rows and columns. `index` returns the place of each
    // in the output.
    //
    // Projections are smooth, so straight lines through a small block of the output tell
    // most of its source cells. Only centres close to the edge of a cell are projected.
    fn points(
        &mut self,
        rows: Range<usize>,
        cols: Range<usize>,
        index: impl Fn(usize, usize) -> usize,
    ) -> Result<Points> {
        let mut points = Points::with_capacity(rows.len() * cols.len());
        let mut blocks = vec![(rows, cols)];
        while let Some((rows, cols)) = blocks.pop() {
            let lines = self.lines(&rows, &cols);
            // Halve a block if its lines leave more than about 64 centres. Any of the four
            // edges of a cell can be too close.
            let cells = rows.len() * cols.len();
            let share = lines.as_ref().map_or(1., |lines| 4. * lines.margin);
            if cells >= 2 * BLOCK && share * cells as f64 > 64. {
                if rows.len() > cols.len() {
                    blocks.extend(halves(rows).map(|rows| (rows, cols.clone())));
                } else {
                    blocks.extend(halves(cols).map(|cols| (rows.clone(), cols)));
                }
                continue;
            }
            let [down, right] = [&rows, &cols].map(|range| 1. / (range.len() - 1).max(1) as f64);
            for (i, row) in rows.enumerate() {
                for (j, col) in cols.clone().enumerate() {
                    let index = index(row, col);
                    let cell = lines
                        .as_ref()
                        .and_then(|lines| lines.cell(i as f64 * down, j as f64 * right));
                    let cell = match cell {
                        Some(cell) => cell,
                        None => self.project(row, col, index)?,
                    };
                    points.push(cell, index);
                }
            }
        }
        points.sort();
        Ok(points)
    }

    // Find the source cell of one centre exactly.
    fn project(&mut self, row: usize, col: usize, index: usize) -> Result<(Zone, usize, usize)> {
        let (lon, lat) = match self.centres.get(index) {
            Some(&centre) => centre,
            None => self.grid.centre(&self.geographic, row, col)?,
        };
        let (level, projections) = (self.level, &mut self.projections);
        Ok(source_cell(&self.geographic, projections, level, lon, lat)?)
    }

    // None if the block is too small, if it could reach into another zone or if a
    // projection fails.
    fn lines(&mut self, rows: &Range<usize>, cols: &Range<usize>) -> Option<Lines> {
        if rows.len() * cols.len() < BLOCK {
            return None;
        }
        let mut zone = None;
        let mut exact = |v: f64, u: f64| {
            let row = rows.start as f64 + 0.5 + v * (rows.len() - 1) as f64;
            let col = cols.start as f64 + 0.5 + u * (cols.len() - 1) as f64;
            let (lon, lat) = self.grid.place(&self.geographic, row, col).ok()?;
            let here = Zone::at(lon, lat).ok()?;
            if *zone.get_or_insert(here) != here {
                return None;
            }
            let (level, projections) = (self.level, &mut self.projections);
            let (r, c) = position(&self.geographic, projections, level, here, lon, lat).ok()?;
            Some([lon, lat, r, c])
        };
        let corners = [
            [exact(0., 0.)?, exact(0., 1.)?],
            [exact(1., 0.)?, exact(1., 1.)?],
        ];
        // Compare the lines with the projections here. A quadratic function shows 3/4 of
        // its largest distance from a line, so allow twice as much. A cubic one can have
        // no distance in the middle.
        const PLACES: [f64; 4] = [0., 0.25, 0.75, 1.];
        let mut off = [1e-9_f64; 4];
        for v in PLACES {
            for u in PLACES {
                let (place, line) = (exact(v, u)?, between(&corners, v, u));
                for n in 0..4 {
                    off[n] = off[n].max(2. * (line[n] - place[n]).abs());
                }
            }
        }
        // Every zone is a box in degrees, so the corners decide for the whole block.
        let zone = zone?;
        for [lon, lat, ..] in corners.as_flattened() {
            for side in [-1., 1.] {
                let (lon, lat) = (lon + side * off[0], lat + side * off[1]);
                if Zone::at(lon, lat.clamp(-90., 90.)).ok()? != zone {
                    return None;
                }
            }
        }
        Some(Lines {
            zone,
            corners: corners.map(|line| line.map(|[_, _, r, c]| [r, c])),
            // Rounding, and iterations that stop early, move a centre by less than 10 µm.
            // That is 1e-4 of the finest cell.
            margin: off[2].max(off[3]) + 1e-4,
        })
    }
}

// The first half comes last, on top of the blocks that are left.
fn halves(range: Range<usize>) -> [Range<usize>; 2] {
    let middle = range.start + range.len() / 2;
    [middle..range.end, range.start..middle]
}

// Source coordinates of a block of output cells, on straight lines between its corners.
struct Lines {
    zone: Zone,
    // Source row and column at the first and last centre of the first and last row.
    corners: [[[f64; 2]; 2]; 2],
    // How far the lines can be off, in source cells.
    margin: f64,
}

impl Lines {
    // The source cell at a place between the first centre (0, 0) and the last (1, 1).
    // None if the edge of a cell is too close to tell.
    fn cell(&self, v: f64, u: f64) -> Option<(Zone, usize, usize)> {
        let place = between(&self.corners, v, u);
        let [r, c] = place.map(|x| x as u32);
        let clear = |x: f64, cell: u32| (x - f64::from(cell) - 0.5).abs() < 0.5 - self.margin;
        (clear(place[0], r) && clear(place[1], c)).then_some((self.zone, r as usize, c as usize))
    }
}

// Go down both sides of a block, and then from one side to the other.
fn between<const N: usize>([first, last]: &[[[f64; N]; 2]; 2], v: f64, u: f64) -> [f64; N] {
    array::from_fn(|n| {
        let west = first[0][n] + (last[0][n] - first[0][n]) * v;
        let east = first[1][n] + (last[1][n] - first[1][n]) * v;
        west + (east - west) * u
    })
}

// Array checks and the kept chunks belong to this snapshot alone.
struct MosaicRead<'a> {
    store: &'a Store,
    layer: &'a Layer<'a>,
    level: Level,
    // Every zone of an overview must record this. Native cells have none.
    provenance: Option<(&'a SnapshotId, Reduction)>,
    paths: HashMap<Zone, ArrayPath>,
    reader: PointReader<'a>,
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
            reader: PointReader::new(store),
            output: Vec::new(),
        }
    }

    async fn gather_grid(&mut self, mut mapping: Mapping<'_>) -> Result<()> {
        let [rows, cols] = mapping.grid.shape();
        // A part of a large grid has 4096 columns. It shares few chunks with the one
        // beside it and most with the one below, which therefore comes next.
        let width = PART / rows.min(256);
        let height = PART / cols.min(width);
        if rows > height {
            self.reader.limit = KEPT;
        }
        for left in (0..cols).step_by(width) {
            for top in (0..rows).step_by(height) {
                let points = mapping.points(
                    top..rows.min(top + height),
                    left..cols.min(left + width),
                    |row, col| row * cols + col,
                )?;
                self.gather(&points, rows * cols).await?;
            }
        }
        Ok(())
    }

    // The output holds `count` cells across all calls.
    async fn gather(&mut self, points: &Points, count: usize) -> Result<()> {
        // Check every array before requesting any of its chunks.
        for zone in points.zones() {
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
        self.reader
            .gather(points, &self.paths, &mut self.output)
            .await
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
    let (row, col) = position(geographic, projections, level, zone, lon, lat)?;
    let (row, col) = (row.floor(), col.floor());
    let [rows, cols] = zone.shape(level);
    if !(0.0..rows as f64).contains(&row) || !(0.0..cols as f64).contains(&col) {
        return Err(GridError::InvalidPoint);
    }
    Ok((zone, row as usize, col as usize))
}

// Row and column of a point in the array of a zone, with fractions of a cell.
fn position(
    geographic: &Proj,
    projections: &mut HashMap<Zone, Proj>,
    level: Level,
    zone: Zone,
    lon: f64,
    lat: f64,
) -> std::result::Result<(f64, f64), GridError> {
    let projection = match projections.entry(zone) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(zone.projection()?),
    };
    count!(projections);
    let (x, y) = transform_xy(geographic, projection, lon.to_radians(), lat.to_radians())?;
    let [size, _, west, _, _, north] = zone.transform(level);
    Ok(((north - y) / size, (x - west) / size))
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

#[cfg(test)]
mod tests {
    use super::*;

    // Compare the cells that lines select with those of projections alone. Returns whether
    // lines can follow the whole grid.
    fn check(grid: &MosaicGrid, level: Level) -> bool {
        let [rows, cols] = grid.shape();
        let mut mapping = Mapping::new(grid, level).unwrap();
        let index = |row, col| row * cols + col;
        let found = mapping.points(0..rows, 0..cols, index).unwrap().list();
        // A single row is too short for lines.
        assert!(cols < BLOCK);
        let expected = (0..rows)
            .flat_map(|row| mapping.points(row..row + 1, 0..cols, index).unwrap().list())
            .collect::<Vec<_>>();
        assert!(found == expected, "{level} {grid:?}");
        mapping.lines(&(0..rows), &(0..cols)).is_some()
    }

    #[test]
    fn lines_stop_at_the_curved_edge_of_a_zone() {
        // Between two of the places that `lines` compares, 84°N bows into the first row.
        let projector = Zone::new(32).unwrap().projector().unwrap();
        let (x, y) = projector.project(9., 84.).unwrap();
        let transform = [100., 0., x - 10_000., 0., -100., y + 59.];
        let grid = MosaicGrid::new(32632, transform, [200; 2]).unwrap();
        assert!(!check(&grid, Level::M100));
    }

    #[test]
    fn lines_select_the_same_cells_as_projections() {
        let mut state = 1_u64;
        let mut random = |low: f64, high: f64| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            low + (high - low) * (state >> 11) as f64 / (1_u64 << 53) as f64
        };
        let mut followed = 0;
        for i in 0..80 {
            let level = Level::ALL[i % 13];
            // From a fifth of a cell to ten cells per pixel.
            let size = level.metres() * random(-1.6, 2.3).exp();
            let [rows, cols] = [(); 2].map(|()| random(1., 200.) as usize);
            // Half of the grids lie around the edge of a zone.
            let near = random(-1e-3, 1e-3) * size;
            let (mut lon, mut lat) = (random(-180., 180.), random(-90., 90.));
            match i % 4 {
                0 => lon = (lon / 6.).round() * 6. + near,
                1 => lat = [-90., -80., 84., 90.][i / 4 % 4] + near,
                _ => {}
            }
            let (lon, lat) = (wrap(lon), lat.clamp(-90., 90.));
            let zone = Zone::at(lon, lat).unwrap();
            let epsg = match random(0., 6.) as u32 {
                0 => 4326,
                1 if lat.abs() < 89. => 3857,
                2 => 5041 + u32::from(lat < 0.),
                3 if zone.id() < 60 => zone.epsg() + 1,
                4 if zone.id() <= 60 => zone.epsg() + 100,
                _ => zone.epsg(),
            };
            let probe = MosaicGrid::new(epsg, [1., 0., 0., 0., -1., 0.], [1; 2]).unwrap();
            let (size, (x, y)) = match &probe.projection {
                None => (size / 111_000., (lon, lat)),
                Some(to) => {
                    let (lon, lat) = (lon.to_radians(), lat.to_radians());
                    let place = transform_xy(&geographic().unwrap(), to, lon, lat);
                    (size, place.unwrap())
                }
            };
            let (sin, cos) = [0., random(0., 6.)][i / 2 % 2].sin_cos();
            let [a, b, d, e] = [size * cos, size * sin, size * sin, -size * cos];
            // The place is in the middle of the grid.
            let [v, u] = [rows, cols].map(|n| n as f64 / 2.);
            let transform = [a, b, x - a * u - b * v, d, e, y - d * u - e * v];
            let Ok(grid) = MosaicGrid::new(epsg, transform, [rows, cols]) else {
                continue;
            };
            followed += usize::from(check(&grid, level));
        }
        assert!(followed > 40, "{followed}");
    }
}
