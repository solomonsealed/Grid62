//! The fixed Grid62 lattice. Rows count south and columns count east.

use std::{fmt, ops::Range};

use proj4rs::{Proj, adaptors::transform_xy};
use thiserror::Error;

pub(crate) const OVERLAP_M: u32 = 5_000;
const NORTH: f64 = 84.0;
const SOUTH: f64 = -80.0;

/// A coordinate or window could not be placed on the grid.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GridError {
    /// A zone ID outside the 60 strips and two caps.
    #[error("zone {0} is outside 1..=62")]
    InvalidZone(u8),
    /// The point has non-finite coordinates or an invalid latitude.
    #[error("expected finite coordinates and latitude in -90..=90 degrees")]
    InvalidPoint,
    /// The geographic box is empty or outside the latitude limits.
    #[error("expected valid [west, south, east, north] bounds in degrees")]
    InvalidBounds,
    /// The centre zone cannot cover the box, even with the overlap.
    #[error("bounds extend beyond one zone and its 5 km overlap")]
    MultipleZones,
    /// The window is empty, out of bounds or too large for this platform.
    #[error("expected a nonempty window inside the zone array")]
    InvalidWindow,
    /// Grid62 cannot project a mosaic onto the requested coordinate system.
    #[error("unsupported mosaic coordinate system EPSG:{0}")]
    UnsupportedCrs(u32),
    /// A mosaic's affine transform is singular or produces invalid coordinates.
    #[error("expected a nonsingular affine transform with valid output coordinates")]
    InvalidTransform,
    /// The coordinate projection failed.
    #[error("could not project coordinates: {0}")]
    Projection(#[from] proj4rs::errors::Error),
}

/// A square cell size. The discriminant is the side length in decimetres.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Level {
    /// 10 centimetres.
    Cm10 = 1,
    /// 50 centimetres.
    Cm50 = 5,
    /// 1 metre.
    M1 = 10,
    /// 2 metres.
    M2 = 20,
    /// 5 metres.
    M5 = 50,
    /// 10 metres.
    M10 = 100,
    /// 20 metres.
    M20 = 200,
    /// 25 metres.
    M25 = 250,
    /// 50 metres.
    M50 = 500,
    /// 100 metres.
    M100 = 1_000,
    /// 200 metres.
    M200 = 2_000,
    /// 500 metres.
    M500 = 5_000,
    /// 1 kilometre.
    Km1 = 10_000,
}

impl Level {
    /// All supported resolutions in order from finest to coarsest.
    pub const ALL: [Self; 13] = [
        Self::Cm10,
        Self::Cm50,
        Self::M1,
        Self::M2,
        Self::M5,
        Self::M10,
        Self::M20,
        Self::M25,
        Self::M50,
        Self::M100,
        Self::M200,
        Self::M500,
        Self::Km1,
    ];

    /// Side length of one projected cell in metres.
    pub fn metres(self) -> f64 {
        f64::from(self as u16) / 10.0
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cm10 => f.write_str("10cm"),
            Self::Cm50 => f.write_str("50cm"),
            Self::Km1 => f.write_str("1km"),
            _ => write!(f, "{}m", self.metres()),
        }
    }
}

/// One of 60 six-degree UTM strips or two UPS polar caps.
///
/// Storage names are `01` through `60`, `upsn` and `upss`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Zone(u8);

impl Zone {
    /// Select a strip by number, or use 61 for UPS north and 62 for UPS south.
    pub fn new(id: u8) -> Result<Self, GridError> {
        match id {
            1..=62 => Ok(Self(id)),
            _ => Err(GridError::InvalidZone(id)),
        }
    }

    /// Find the primary zone of a WGS 84 point in degrees.
    ///
    /// Longitude wraps at the date line, which belongs to zone 1. Strips
    /// have uniform width even in Norway and Svalbard.
    pub fn at(lon: f64, lat: f64) -> Result<Self, GridError> {
        let (lon, lat) = geographic_point(lon, lat)?;
        let id = if lat >= NORTH {
            61
        } else if lat < SOUTH {
            62
        } else {
            (31.0 + (lon / 6.0).floor()) as u8
        };
        Self::new(id)
    }

    /// Build a reusable WGS 84 point converter for this zone.
    ///
    /// Use `window.zone().projector()?` to keep all vertices in the same
    /// coordinate system, including those in a neighbouring zone's overlap.
    pub fn projector(self) -> Result<Projector, GridError> {
        Ok(Projector {
            geographic: Proj::from_proj_string("+proj=longlat +datum=WGS84")?,
            projected: self.projection()?,
        })
    }

    /// Numeric zone ID in 1..=62.
    pub fn id(self) -> u8 {
        self.0
    }

    /// EPSG code for storage. Northings remain negative south of the equator
    /// in UTM strips, so both hemispheres use the northern projection.
    pub fn epsg(self) -> u32 {
        match self.0 {
            61 => 5041,
            62 => 5042,
            id => 32600 + u32::from(id),
        }
    }

    /// Array shape as `[rows, columns]` at a given resolution.
    pub fn shape(self, level: Level) -> [usize; 2] {
        let metres = if self.0 <= 60 {
            [18_400_000, 800_000]
        } else {
            [4_000_000; 2]
        };
        metres.map(|m| m * 10 / level as usize)
    }

    /// Affine transform of cell corners as `[size, 0, west, 0, -size, north]` in metres.
    pub fn transform(self, level: Level) -> [f64; 6] {
        self.transform_at(level, 0, 0)
    }

    fn transform_at(self, level: Level, row: usize, col: usize) -> [f64; 6] {
        // Subtract in whole decimetres to retain precision near the equator.
        let (left, top) = if self.0 <= 60 {
            (1_000_000, 94_000_000)
        } else {
            (0, 40_000_000)
        };
        let west = (left + col as i64 * level as i64) as f64 / 10.0;
        let north = (top - row as i64 * level as i64) as f64 / 10.0;
        let size = level.metres();
        [size, 0.0, west, 0.0, -size, north]
    }

    pub(crate) fn projection(self) -> Result<Proj, GridError> {
        let name = match self.0 {
            61 => "ups".to_owned(),
            62 => "ups +south".to_owned(),
            id => format!("utm +zone={id}"),
        };
        Ok(Proj::from_proj_string(&format!(
            "+proj={name} +datum=WGS84"
        ))?)
    }

    fn latitude_range(self) -> (f64, f64) {
        let margin = f64::from(OVERLAP_M) / 110_574.0; // minimum metres per degree of latitude
        match self.0 {
            61 => (NORTH - margin, 90.0),
            62 => (-90.0, SOUTH + margin),
            _ => (SOUTH - margin, NORTH + margin),
        }
    }

    fn meridian(self) -> f64 {
        6.0 * f64::from(self.0) - 183.0
    }

    // Angular half-width of a UTM strip and its overlap along a WGS 84 parallel.
    fn half_width(lat: f64) -> f64 {
        let (sin, cos) = lat.to_radians().sin_cos();
        let flattening = 1.0 / 298.257_223_563;
        let radius = 6_378_137.0 * cos / (1.0 - flattening * (2.0 - flattening) * sin * sin).sqrt();
        3.0 + (f64::from(OVERLAP_M) / radius).to_degrees()
    }

    pub(crate) fn covers(self, centre: f64, span: f64, south: f64, north: f64) -> bool {
        let (min, max) = self.latitude_range();
        // The parallel closest to the equator has the least overlap in degrees.
        south >= min
            && north <= max
            && (self.0 > 60
                || wrap(centre - self.meridian()).abs() + span / 2.0
                    <= Self::half_width(0.0_f64.clamp(south, north)))
    }

    // Bound all candidate cells. The exact footprint is checked again at each centre.
    pub(crate) fn clip(self, [west, south, east, north]: [f64; 4]) -> Option<[f64; 4]> {
        let (min, max) = self.latitude_range();
        let south = south.max(min);
        let north = north.min(max);
        if south > north {
            return None;
        }
        if self.0 > 60 {
            return Some([west, south, east, north]);
        }

        // The overlap is widest towards the poles. Align the source to the
        // strip's meridian so a date-line crossing works from either side.
        let width = Self::half_width(south.abs().max(north.abs()));
        let mid = self.meridian();
        let origin = mid + wrap(west - mid);
        let mut left = f64::INFINITY;
        let mut right = f64::NEG_INFINITY;
        for start in [origin - 360.0, origin, origin + 360.0] {
            let lo = start.max(mid - width);
            let hi = (start + (east - west)).min(mid + width);
            if lo <= hi {
                left = left.min(lo);
                right = right.max(hi);
            }
        }
        (left <= right).then_some([left, south, right, north])
    }
}

impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            61 => f.write_str("upsn"),
            62 => f.write_str("upss"),
            id => write!(f, "{id:02}"),
        }
    }
}

/// Convert between WGS 84 degrees and projected metres in one fixed zone.
///
/// Construct once with [`Zone::projector`] and reuse for all points. A
/// successful projection can fall outside the zone's array or a [`Window`].
///
/// ```
/// use grid62::Zone;
///
/// let projector = Zone::new(32)?.projector()?;
/// let (west, _) = projector.project(11.99, 60.0)?;
/// let (east, north) = projector.project(12.01, 60.0)?;
/// assert!((east - west - 1114.79).abs() < 0.01);
/// let (lon, lat) = projector.unproject(east, north)?;
/// assert!((lon - 12.01).abs() < 1e-8 && (lat - 60.0).abs() < 1e-8);
/// # Ok::<(), grid62::GridError>(())
/// ```
#[derive(Clone, Debug)]
pub struct Projector {
    geographic: Proj,
    projected: Proj,
}

impl Projector {
    /// Project longitude and latitude in degrees to (easting, northing) in metres.
    ///
    /// Longitude wraps at the date line. UTM northings are negative south
    /// of the equator. Both inputs must be finite and latitude within ±90°.
    pub fn project(&self, lon: f64, lat: f64) -> Result<(f64, f64), GridError> {
        let (lon, lat) = geographic_point(lon, lat)?;
        let (x, y) = transform_xy(
            &self.geographic,
            &self.projected,
            lon.to_radians(),
            lat.to_radians(),
        )?;
        projected_point(x, y)
    }

    /// Convert finite easting and northing in metres to (longitude, latitude)
    /// in degrees. Longitude is wrapped into `[-180, 180)`.
    pub fn unproject(&self, easting: f64, northing: f64) -> Result<(f64, f64), GridError> {
        let (x, y) = projected_point(easting, northing)?;
        let (lon, lat) = transform_xy(&self.projected, &self.geographic, x, y)?;
        geographic_point(lon.to_degrees(), lat.to_degrees())
    }
}

fn geographic_point(lon: f64, lat: f64) -> Result<(f64, f64), GridError> {
    if !lon.is_finite() || !(-90.0..=90.0).contains(&lat) {
        return Err(GridError::InvalidPoint);
    }
    Ok((wrap(lon), lat))
}

fn projected_point(x: f64, y: f64) -> Result<(f64, f64), GridError> {
    if !x.is_finite() || !y.is_finite() {
        return Err(GridError::InvalidPoint);
    }
    Ok((x, y))
}

pub(crate) fn longitude_span([west, south, east, north]: [f64; 4]) -> Result<f64, GridError> {
    let span = if east < west {
        east + 360.0 - west
    } else {
        east - west
    };
    if !(span > 0.0 && span <= 360.0 && south >= -90.0 && south < north && north <= 90.0) {
        return Err(GridError::InvalidBounds);
    }
    Ok(span)
}

pub(crate) fn wrap(lon: f64) -> f64 {
    let lon = lon % 360.0;
    if lon >= 180.0 {
        lon - 360.0
    } else if lon < -180.0 {
        lon + 360.0
    } else {
        lon
    }
}

/// A nonempty rectangle of cells in one zone at one resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    zone: Zone,
    level: Level,
    row: usize,
    col: usize,
    rows: usize,
    cols: usize,
}

impl Window {
    /// Rows and columns in one storage chunk, at every resolution.
    pub const CHUNK_SIDE: usize = 1000;

    /// Select array cells by their zero-based starting row and column and counts.
    /// This checks the array extent only. A particular layer may have no data there.
    pub fn new(
        zone: Zone,
        level: Level,
        row: usize,
        col: usize,
        rows: usize,
        cols: usize,
    ) -> Result<Self, GridError> {
        let [height, width] = zone.shape(level);
        if rows == 0
            || cols == 0
            || rows > height.saturating_sub(row)
            || cols > width.saturating_sub(col)
            || rows.checked_mul(cols).is_none()
        {
            return Err(GridError::InvalidWindow);
        }
        Ok(Self {
            zone,
            level,
            row,
            col,
            rows,
            cols,
        })
    }

    /// Enclose WGS 84 `[west, south, east, north]` bounds in degrees at one metre.
    /// See [`Self::at_level`] for date-line and zone boundaries.
    pub fn around(bounds: [f64; 4]) -> Result<Self, GridError> {
        Self::at_level(bounds, Level::M1)
    }

    /// Enclose WGS 84 `[west, south, east, north]` bounds in degrees at a chosen resolution.
    ///
    /// East less than west crosses the date line. The rectangle may include cells
    /// outside the bounds. The entire box must fit the zone of its centre, including
    /// the 5 km overlap on each side.
    pub fn at_level([west, south, east, north]: [f64; 4], level: Level) -> Result<Self, GridError> {
        let span = longitude_span([west, south, east, north])?;
        let centre = west + span / 2.0;
        let zone = Zone::at(centre, (south + north) / 2.0)?;
        if !zone.covers(centre, span, south, north) {
            return Err(GridError::MultipleZones);
        }
        Self::project(zone, level, [west, south, west + span, north])
    }

    /// Select one storage chunk by its zero-based `[row, column]` in the chunk grid.
    ///
    /// These are the numbers in the Zarr key `c/{row}/{column}`. The window
    /// stops at the array edge, although a stored chunk always holds
    /// [`Self::CHUNK_SIDE`] rows and columns. Use [`Self::transform`] with the
    /// window's size to outline the chunk in metres.
    pub fn at_chunk(zone: Zone, level: Level, [row, col]: [usize; 2]) -> Result<Self, GridError> {
        let [height, width] = zone.shape(level);
        let row = row.saturating_mul(Self::CHUNK_SIDE);
        let col = col.saturating_mul(Self::CHUNK_SIDE);
        let rows = height.saturating_sub(row).min(Self::CHUNK_SIDE);
        let cols = width.saturating_sub(col).min(Self::CHUNK_SIDE);
        Self::new(zone, level, row, col, rows, cols)
    }

    pub(crate) fn project(
        zone: Zone,
        level: Level,
        [west, south, east, north]: [f64; 4],
    ) -> Result<Self, GridError> {
        let span = east - west;
        let projector = zone.projector()?;
        let [size, _, left, _, _, top] = zone.transform(level);
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        let mut chord = 0.0_f64;
        // Project all four edges. Curved edges can extend beyond their corners.
        for (x, y, dx, dy) in [
            (west, south, span, 0.0),
            (west, north, span, 0.0),
            (west, south, 0.0, north - south),
            (east, south, 0.0, north - south),
        ] {
            let mut previous: Option<(f64, f64)> = None;
            for i in 0..=128 {
                let t = f64::from(i) / 128.0;
                let (e, n) = projector.project(x + t * dx, y + t * dy)?;
                if let Some((last_e, last_n)) = previous {
                    chord = chord.max((e - last_e).hypot(n - last_n));
                }
                previous = Some((e, n));
                x0 = x0.min(e - left);
                x1 = x1.max(e - left);
                y0 = y0.min(top - n);
                y1 = y1.max(top - n);
            }
        }
        // Grid version 1 allows 2% of the longest chord for curvature between samples.
        let pad = chord * 0.02;
        let col = ((x0 - pad) / size).floor() as usize;
        let row = ((y0 - pad) / size).floor() as usize;
        let end_col = ((x1 + pad) / size).ceil() as usize;
        let end_row = ((y1 + pad) / size).ceil() as usize;
        Self::new(
            zone,
            level,
            row,
            col,
            end_row.saturating_sub(row),
            end_col.saturating_sub(col),
        )
    }

    /// Zone containing this window.
    pub fn zone(self) -> Zone {
        self.zone
    }

    /// Cell size of this window.
    pub fn level(self) -> Level {
        self.level
    }

    /// First row, counting south from the array's north edge.
    pub fn row(self) -> usize {
        self.row
    }

    /// First column, counting east from the array's west edge.
    pub fn col(self) -> usize {
        self.col
    }

    /// Height in cells.
    pub fn rows(self) -> usize {
        self.rows
    }

    /// Width in cells.
    pub fn cols(self) -> usize {
        self.cols
    }

    /// Affine transform of window cell corners in the same order as [`Zone::transform`].
    pub fn transform(self) -> [f64; 6] {
        self.zone.transform_at(self.level, self.row, self.col)
    }

    // Whether a strip and its overlap cover the whole window. In projected
    // metres the strip narrows away from the equator, and parallels bow
    // towards the pole at the central meridian. The corners and the points
    // nearest that meridian therefore decide for every cell.
    pub(crate) fn covered(self) -> Result<bool, GridError> {
        let projector = self.zone.projector()?;
        let [size, _, west, _, _, north] = self.transform();
        let east = west + self.cols as f64 * size;
        let south = north - self.rows as f64 * size;
        for x in [west, east, 500_000_f64.clamp(west, east)] {
            for y in [south, north] {
                let (lon, lat) = projector.unproject(x, y)?;
                if !self.zone.covers(lon, 0.0, lat, lat) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Split this window at storage chunk boundaries.
    ///
    /// Parts run north to south, then west to east, and cover every cell once.
    /// This is arithmetic on the grid alone. It needs no store, allocates
    /// nothing and does not say which chunks exist.
    ///
    /// # Example
    ///
    /// Copy the cells of four chunks into one array with north at the top.
    ///
    /// ```
    /// use grid62::{Level, Window, Zone};
    ///
    /// # fn main() -> Result<(), grid62::GridError> {
    /// let side = Window::CHUNK_SIDE;
    /// let window = Window::new(Zone::new(10)?, Level::M1, 999, 999, 2, 2)?;
    /// let mut output = vec![f32::NAN; window.rows() * window.cols()];
    /// for part in window.chunks() {
    ///     // Stands in for a decoded chunk of side × side values.
    ///     let [r, c] = part.chunk;
    ///     let chunk = vec![(10 * r + c) as f32; side * side];
    ///
    ///     let [top, left] = part.offset;
    ///     let width = part.cols.len();
    ///     for (i, row) in part.rows.enumerate() {
    ///         let from = row * side + part.cols.start;
    ///         let to = (top + i) * window.cols() + left;
    ///         output[to..to + width].copy_from_slice(&chunk[from..from + width]);
    ///     }
    /// }
    /// assert_eq!(output, [0., 1., 10., 11.]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn chunks(self) -> impl Iterator<Item = ChunkPart> {
        let [rows, cols] = self.chunk_ranges();
        rows.flat_map(move |r| cols.clone().map(move |c| self.part([r, c])))
    }

    // Chunk rows and columns that this window touches.
    pub(crate) fn chunk_ranges(self) -> [Range<usize>; 2] {
        let side = Self::CHUNK_SIDE;
        [
            self.row / side..(self.row + self.rows).div_ceil(side),
            self.col / side..(self.col + self.cols).div_ceil(side),
        ]
    }

    // The cells of this window in one chunk that it touches.
    pub(crate) fn within(self, chunk: [usize; 2]) -> Self {
        let part = self.part(chunk);
        let [top, left] = part.offset;
        self.block(
            &(top..top + part.rows.len()),
            &(left..left + part.cols.len()),
        )
    }

    // Some rows and columns of this window, counted from its corner.
    pub(crate) fn block(self, rows: &Range<usize>, cols: &Range<usize>) -> Self {
        Self {
            row: self.row + rows.start,
            col: self.col + cols.start,
            rows: rows.len(),
            cols: cols.len(),
            ..self
        }
    }

    // The caller guarantees that this chunk and window intersect.
    pub(crate) fn part(self, chunk: [usize; 2]) -> ChunkPart {
        let clip = |i: usize, start: usize, len: usize| {
            let origin = i * Self::CHUNK_SIDE;
            let first = start.max(origin);
            let end = (start + len).min(origin + Self::CHUNK_SIDE);
            (first - origin..end - origin, first - start)
        };
        let (rows, top) = clip(chunk[0], self.row, self.rows);
        let (cols, left) = clip(chunk[1], self.col, self.cols);
        ChunkPart {
            chunk,
            rows,
            cols,
            offset: [top, left],
        }
    }
}

/// The cells that one storage chunk contributes to a [`Window`].
///
/// Positions count whole cells from zero, south along rows and east along
/// columns. Range ends are exclusive. See [`Window::chunks`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkPart {
    /// `[row, column]` of the chunk in the chunk grid, counted in chunks.
    /// [`Window::at_chunk`] returns its full footprint.
    pub chunk: [usize; 2],
    /// Rows to take, counted from the chunk's north edge.
    pub rows: Range<usize>,
    /// Columns to take, counted from the chunk's west edge.
    pub cols: Range<usize>,
    /// `[row, column]` in the window of the first cell, at the northwest corner.
    pub offset: [usize; 2],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_boundaries_and_storage_names() {
        for (lon, lat, id, name, epsg) in [
            (180.0, 0.0, 1, "01", 32601),
            (-180.0, 0.0, 1, "01", 32601),
            (179.999, 0.0, 60, "60", 32660),
            (10.0, -80.0, 32, "32", 32632),
            (10.0, -80.01, 62, "upss", 5042),
            (10.0, 84.0, 61, "upsn", 5041),
        ] {
            let zone = Zone::at(lon, lat).unwrap();
            assert_eq!(zone.id(), id);
            assert_eq!(zone.to_string(), name);
            assert_eq!(zone.epsg(), epsg);
        }
    }

    #[test]
    fn array_shapes_and_resolutions() {
        let strip = Zone::new(10).unwrap();
        assert_eq!(strip.shape(Level::Cm10), [184_000_000, 8_000_000]);
        assert_eq!(strip.shape(Level::M25), [736_000, 32_000]);
        assert_eq!(strip.shape(Level::Km1), [18_400, 800]);
        assert_eq!(Zone::new(61).unwrap().shape(Level::M25), [160_000; 2]);
        let first_south = Window::new(strip, Level::Cm10, 94_000_001, 0, 1, 1).unwrap();
        assert_eq!(first_south.transform()[5], -0.1);
        assert_eq!(
            Level::ALL.map(|level| level.to_string()),
            [
                "10cm", "50cm", "1m", "2m", "5m", "10m", "20m", "25m", "50m", "100m", "200m",
                "500m", "1km"
            ]
        );
    }

    #[test]
    fn seattle_matches_the_reference_grid() {
        let window = Window::around([-122.32, 47.646, -122.288, 47.663]).unwrap();
        assert_eq!(window.zone().id(), 10);
        assert_eq!([window.row(), window.col()], [4_120_908, 451_053]);
        assert_eq!([window.rows(), window.cols()], [1_913, 2_422]);
        assert_eq!(
            window.transform(),
            [1.0, 0.0, 551_053.0, 0.0, -1.0, 5_279_092.0]
        );
    }

    #[test]
    fn windows_cross_the_date_line_and_zone_edges_only_within_the_overlap() {
        let date_line = Window::around([179.999, -0.001, -179.999, 0.001]).unwrap();
        assert_eq!(date_line.zone().id(), 1);
        assert!((220..230).contains(&date_line.cols()));
        let window = Window::at_level([11.99, 60.0, 12.01, 60.01], Level::M25).unwrap();
        assert_eq!(window.zone().id(), 33);
        assert_eq!(window.level(), Level::M25);
        assert!(Window::around([-0.0449, -0.01, 0.0449, 0.01]).is_ok());
        assert!(matches!(
            Window::around([-0.045, -0.01, 0.045, 0.01]),
            Err(GridError::MultipleZones)
        ));
    }

    #[test]
    fn polar_and_southern_windows_contain_projected_control_points() {
        for (lon, lat, id, x, y) in [
            (12.25, 85.05, 61, 2_116_675.684, 1_462_624.380),
            (12.25, -85.05, 62, 2_116_675.684, 2_537_375.620),
            (157.25, -20.25, 57, 317_209.828, -2_240_113.098),
        ] {
            let window = Window::around([lon - 1e-7, lat - 1e-7, lon + 1e-7, lat + 1e-7]).unwrap();
            let [_, _, west, _, _, north] = window.transform();
            assert_eq!(window.zone().id(), id);
            assert!((west..west + 1.0).contains(&x));
            assert!((north - 1.0..north).contains(&y));
        }
    }

    #[test]
    fn polar_windows_include_the_curved_edges_between_corners() {
        for (south, north, id) in [(89.99, 90.0, 61), (-90.0, -89.99, 62)] {
            let window = Window::around([-180.0, south, 180.0, north]).unwrap();
            assert_eq!(window.zone().id(), id);
            assert_eq!(window.rows(), window.cols());
            assert!((2_220..2_230).contains(&window.rows()));
        }
    }

    #[test]
    fn six_outline_points_decide_whether_a_strip_covers_a_window() {
        // Compare with every cell corner, not just the outline.
        let brute = |w: Window| {
            let projector = w.zone.projector().unwrap();
            let [size, _, west, _, _, north] = w.transform();
            (0..=w.rows).all(|row| {
                (0..=w.cols).all(|col| {
                    let (x, y) = (west + col as f64 * size, north - row as f64 * size);
                    let (lon, lat) = projector.unproject(x, y).unwrap();
                    w.zone.covers(lon, 0.0, lat, lat)
                })
            })
        };
        let mut found = [0; 2];
        for id in [1, 32] {
            let zone = Zone::new(id).unwrap();
            // The northern limit, 47°N, the equator and the southern limit.
            for row in [66, 75, 4_190, 9_395, 18_260, 18_285] {
                for col in (0..790).step_by(18) {
                    let window = Window::new(zone, Level::Km1, row, col, 10, 10).unwrap();
                    let covered = window.covered().unwrap();
                    assert_eq!(covered, brute(window), "{window:?}");
                    found[usize::from(covered)] += 1;
                }
            }
            // This northern edge crosses the limit only near the meridian.
            let edge = |row, col, cols| Window::new(zone, Level::M100, row, col, 1, cols).unwrap();
            for (window, covered) in [
                (edge(668, 3_700, 1), true),
                (edge(668, 4_000, 1), false),
                (edge(668, 4_299, 1), true),
                (edge(668, 3_700, 600), false),
                (edge(669, 3_700, 600), true),
            ] {
                assert_eq!(brute(window), covered, "{window:?}");
                assert_eq!(window.covered().unwrap(), covered, "{window:?}");
            }
        }
        assert!(found[0] > 50 && found[1] > 50, "{found:?}");
    }

    #[test]
    fn invalid_inputs_do_not_wrap_array_indexes() {
        assert!(Zone::new(0).is_err());
        assert!(Zone::new(63).is_err());
        assert!(Zone::at(f64::NAN, 0.0).is_err());
        assert!(Zone::at(0.0, 90.001).is_err());
        assert!(Window::around([0.0, 0.0, 0.0, 1.0]).is_err());
        assert!(Window::around([0.0, 0.0, 1.0, f64::NAN]).is_err());
        let zone = Zone::new(1).unwrap();
        assert!(Window::new(zone, Level::Km1, 18_399, 799, 1, 1).is_ok());
        assert!(Window::new(zone, Level::Km1, 18_399, 799, 1, 2).is_err());
        assert!(Window::new(zone, Level::M1, 0, 0, 0, 1).is_err());
        assert!(Window::new(zone, Level::M1, usize::MAX, 0, 1, 1).is_err());
        assert!(Window::new(zone, Level::M1, 1, 0, usize::MAX, 1).is_err());
    }
}
