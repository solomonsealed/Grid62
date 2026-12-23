//! Web Mercator tiles on the standard north-origin XYZ grid.

use crate::{Error, Level, MosaicGrid, Result};

const EARTH_RADIUS: f64 = 6_378_137.0;
// A square centred on the origin, with the equatorial circumference as its side.
const HALF_WORLD: f64 = std::f64::consts::PI * EARTH_RADIUS;

/// A 256 × 256 Web Mercator tile. At zoom zero one tile covers the world
/// between latitudes ±85.05112878° (atan(sinh(π))). The poles are clipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct XyzTile {
    zoom: u8,
    x: u32,
    y: u32,
}

impl XyzTile {
    /// Width and height in pixels.
    pub const SIDE: usize = 256;
    /// Finest supported zoom, about 0.0093 projected metres per pixel.
    pub const MAX_ZOOM: u8 = 24;

    /// Address a tile by zoom, column and row, starting in the northwest.
    ///
    /// Columns increase east and wrap modulo 2^zoom at the date line.
    /// Rows increase south. Zoom above [`Self::MAX_ZOOM`] or a row outside
    /// `0..2^zoom` returns [`Error::InvalidTile`].
    pub fn new(zoom: u8, x: i64, y: i64) -> Result<Self> {
        if zoom > Self::MAX_ZOOM || !(0..(1_i64 << zoom)).contains(&y) {
            return Err(Error::InvalidTile { zoom, row: y });
        }
        Ok(Self {
            zoom,
            x: x.rem_euclid(1_i64 << zoom) as u32,
            y: y as u32,
        })
    }

    /// Outer edges `[west, south, east, north]` in EPSG:3857 metres.
    pub fn bounds(self) -> [f64; 4] {
        // Compute shared edges from the same integer index on both tiles.
        let count = f64::from(1_u32 << self.zoom);
        let edge = |i: u32| HALF_WORLD * (2.0 * f64::from(i) / count - 1.0);
        [
            edge(self.x),
            -edge(self.y + 1),
            edge(self.x + 1),
            -edge(self.y),
        ]
    }

    /// The north-up output grid for [`View::sample`](crate::View::sample). Pixel centres
    /// are half a step inside each edge, with no duplicated border samples.
    ///
    /// The [XYZ example](https://github.com/solomonsealed/Grid62/blob/main/examples/xyz.rs)
    /// turns the sampled cells into a coloured image.
    pub fn grid(self) -> Result<MosaicGrid> {
        let [west, _, _, north] = self.bounds();
        let step = 2.0 * HALF_WORLD / f64::from(1_u32 << self.zoom) / Self::SIDE as f64;
        MosaicGrid::new(3857, [step, 0., west, 0., -step, north], [Self::SIDE; 2])
    }

    /// Choose the overview of a layer with `native` cells that suits this tile.
    ///
    /// This is the coarsest level whose cells are no larger than a pixel on
    /// the ground at the tile's centre latitude. A pixel then spans fewer
    /// than five cells per side, except where 1 km cells are the coarsest.
    /// `None` means that native cells fit best.
    ///
    /// ```
    /// # use grid62::{Level, XyzTile};
    /// // Pixels are about 103 m wide in Seattle and 153 m on the equator.
    /// let seattle = XyzTile::new(10, 164, 357)?;
    /// assert_eq!(seattle.overview_level(Level::M1), Some(Level::M100));
    /// // At zoom 15 they are about 3 m, finer than the 5 m overview.
    /// let street = XyzTile::new(15, 5251, 11435)?;
    /// assert_eq!(street.overview_level(Level::M1), None);
    /// # Ok::<(), grid62::Error>(())
    /// ```
    pub fn overview_level(self, native: Level) -> Option<Level> {
        let [_, south, _, north] = self.bounds();
        let step = (north - south) / Self::SIDE as f64;
        // Mercator stretches the ground by 1 / cos(latitude) = cosh(y / radius).
        let pixel = step / ((south + north) / 2.0 / EARTH_RADIUS).cosh();
        native
            .overviews()
            .take_while(|level| level.metres() <= pixel)
            .last()
    }
}
