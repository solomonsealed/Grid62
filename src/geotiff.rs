//! Read a north-up WGS 84 raster for use with the geographic writer.

use std::{
    io::{ErrorKind, Read, Seek},
    mem,
    ops::Range,
};

mod info;
mod utm;

use crate::{
    Import, Level, SnapshotId, World, Zone,
    write_from::{LIMIT, Source, message, stage_samples},
};
pub use info::GeoTiffInfo;
use info::{TO_FLOAT32, convert};
use utm::Utm;

use thiserror::Error;
use tiff::{
    TiffError, TiffResult,
    decoder::{ChunkType, Decoder, DecodingResult, DecodingSampleType, Limits},
    tags::Tag,
};

/// Errors raised when opening or sampling a GeoTIFF.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GeoTiffError {
    /// The TIFF decoder could not read the image or a required tag.
    #[error(transparent)]
    Decode(#[from] tiff::TiffError),
    /// The file falls outside the supported GeoTIFF subset.
    #[error("unsupported GeoTIFF: {0}")]
    Unsupported(&'static str),
    /// The file needs a conversion before import. The message says what the
    /// reader found and, where GDAL can convert it, ends with the command. It
    /// warns if the conversion changes values or can misplace them.
    #[error("unsupported GeoTIFF: {0}")]
    NeedsConversion(String),
    /// The TIFF compression code cannot be decoded by this reader.
    #[error(
        "unsupported TIFF compression {0}. Repack with gdal_translate -co TILED=YES -co COMPRESS=DEFLATE input.tif output.tif"
    )]
    UnsupportedCompression(u16),
    /// The coordinate transformation failed.
    #[error("could not project GeoTIFF coordinates: {0}")]
    Projection(#[from] proj4rs::errors::Error),
    /// The cache cannot hold one decoded tile or strip.
    #[error("one GeoTIFF block requires {required} bytes, cache budget is {available}")]
    CacheTooSmall {
        /// Decoded size of the largest tile or strip in bytes.
        required: usize,
        /// Cache budget in bytes.
        available: usize,
    },
    /// The source window is empty, outside the image or the wrong size for the output.
    #[error("expected a nonempty image window matching the output length")]
    InvalidWindow,
}

use GeoTiffError::Unsupported;

/// How [streaming imports](World::write_geotiff_with_policy) handle NaN
/// and GDAL no-data pixels inside the GeoTIFF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum NoDataPolicy {
    /// Keep the previous value when applying a patch.
    #[default]
    Preserve,
    /// Clear the previous value when replacing a survey rectangle.
    Clear,
}

/// A single-band, north-up WGS 84 GeoTIFF, decoded into memory.
///
/// Accepts longitude and latitude in degrees (EPSG:4326) or UTM in metres
/// (EPSG:32601–32660 and 32701–32760). UTM images must lie in the declared
/// hemisphere within 80°S to 84°N and 100,000 to 900,000 m easting.
///
/// Enable the `geotiff` feature. Decode outside the async writer so file I/O
/// never holds an Icechunk session open. The image must have at most 2²⁶
/// pixels and fit the TIFF decoder's memory limits.
///
/// ```no_run
/// # use grid62::{World, GeoTiff, Level};
/// # async fn import(world: &World) -> Result<(), Box<dyn std::error::Error>> {
/// let file = std::fs::File::open("elevation.tif")?;
/// let dem = GeoTiff::read(std::io::BufReader::new(file))?;
/// world.write_raster("elevation", Level::M25, &dem).await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
pub struct GeoTiff {
    raster: Raster,
    // The tiles or strips, row by row from the north-west corner.
    blocks: Vec<Pixels>,
    block_shape: [u32; 2],
}

impl GeoTiff {
    /// Decode the first image. Accepts uint8, uint16, int16 and float32 samples
    /// with PixelIsArea registration, one tiepoint and a positive pixel scale.
    pub fn read(reader: impl Read + Seek) -> Result<Self, GeoTiffError> {
        let mut tiff = Decoder::new(reader)?;
        let raster = Raster::read(&mut tiff)?;
        if u64::from(raster.info.shape[1]) * u64::from(raster.info.shape[0]) > 1 << 26 {
            return Err(Unsupported("expected 1 to 2²⁶ pixels"));
        }
        let [rows, cols] = raster.info.shape;
        let (width, height) = tiff.chunk_dimensions();
        let blocks = (0..rows.div_ceil(height) * cols.div_ceil(width))
            .map(|index| read_block(&mut tiff, &raster, index))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            raster,
            blocks,
            block_shape: [height, width],
        })
    }

    /// The source image header, including its native transform.
    pub fn info(&self) -> &GeoTiffInfo {
        &self.raster.info
    }

    /// Geographic envelope as `[west, south, east, north]` in degrees.
    /// For UTM inputs this can include points outside the source rectangle.
    /// East less than west indicates a date-line crossing.
    pub fn bounds(&self) -> [f64; 4] {
        self.raster.bounds
    }

    /// Sample the containing pixel. Outside, NaN and GDAL no-data samples
    /// return `None`, preserving existing values during [`crate::World::write_from`].
    /// To import the whole image, [`World::write_raster`] is several times faster.
    pub fn sample(&self, lon: f64, lat: f64) -> Option<f32> {
        self.value(self.raster.pixel(lon, lat).ok()??)
    }

    fn value(&self, (col, row): (u32, u32)) -> Option<f32> {
        let [height, width] = self.block_shape;
        let across = self.raster.info.shape[1].div_ceil(width);
        let block = &self.blocks[(row / height * across + col / width) as usize];
        self.raster.valid(block.get(col % width, row % height))
    }
}

/// A seekable, windowed source for the same GeoTIFF subset as [`GeoTiff`].
///
/// Reads only the tiles or strips needed for the requested pixels. Decoding
/// and file I/O are synchronous, including during [`World::write_geotiff`].
///
/// ```no_run
/// # use grid62::{GeoTiffReader, Level, World};
/// # async fn import(world: &World) -> Result<(), Box<dyn std::error::Error>> {
/// let file = std::fs::File::open("elevation.tif")?;
/// let mut dem = GeoTiffReader::new(std::io::BufReader::new(file), 8 << 20)?;
/// world.write_geotiff("elevation", Level::M25, &mut dem).await?;
/// # Ok(()) }
/// ```
pub struct GeoTiffReader<R: Read + Seek> {
    decoder: Decoder<R>,
    raster: Raster,
    block_width: u32,
    block_height: u32,
    blocks_across: u32,
    capacity: usize,
    cache: Vec<Block>,
    // Where each tile or strip of the file is in the cache.
    places: Vec<Option<u32>>,
    // The block that had to go last, or the one that took its place.
    hand: usize,
}

struct Block {
    index: u32,
    used: bool,
    pixels: Pixels,
}

// Pair each intersecting block's origin with the requested part of that block.
fn block_spans(range: &Range<u32>, size: u32) -> impl Iterator<Item = (u32, Range<u32>)> {
    (range.start / size..range.end.div_ceil(size)).map(move |index| {
        let origin = index * size;
        let end = range.end.min(origin.saturating_add(size));
        (origin, range.start.max(origin)..end)
    })
}

impl<R: Read + Seek> GeoTiffReader<R> {
    /// Open the first image and validate its layout without decoding pixel data.
    ///
    /// `cache_bytes` bounds decoded source samples, including the block being
    /// loaded. It must fit the largest tile or strip in the source sample type.
    /// An image narrower than its tiles can take more: one tile with its padding.
    /// TIFF metadata, codec scratch space, the caller's buffers and Icechunk
    /// storage are separate. The TIFF decoder's default limits on individual
    /// blocks and tags still apply.
    ///
    /// An import visits one square of 1,000 × 1,000 cells after the other. For a
    /// file with strips, allow for all rows that such a square covers. Otherwise
    /// each strip is decoded again for every square across the raster.
    pub fn new(reader: R, cache_bytes: usize) -> Result<Self, GeoTiffError> {
        let mut decoder = Decoder::new(reader)?;
        let raster = Raster::read(&mut decoder)?;
        let (block_width, block_height) = decoder.chunk_dimensions();
        let blocks_across = raster.info.shape[1].div_ceil(block_width);
        let count = blocks_across
            .checked_mul(raster.info.shape[0].div_ceil(block_height))
            .ok_or(Unsupported("too many tiles or strips"))?;

        // The first block is always full-sized unless the image itself is
        // smaller.
        let layout = decoder.image_chunk_buffer_layout(0)?;
        if cache_bytes < layout.len {
            return Err(GeoTiffError::CacheTooSmall {
                required: layout.len,
                available: cache_bytes,
            });
        }
        // Blocks keep the padding of their rows on decode, which is more than
        // the size above only if the image is narrower than its tiles.
        let (_, rows) = decoder.chunk_data_dimensions(0);
        let block_bytes = row_bytes(&mut decoder, 0)?.saturating_mul(rows as usize);
        let mut limits = Limits::default();
        limits.decoding_buffer_size = limits.decoding_buffer_size.min(block_bytes);
        Ok(Self {
            decoder: decoder.with_limits(limits),
            raster,
            block_width,
            block_height,
            blocks_across,
            // Keeping a tiny block takes more memory than its samples.
            capacity: (cache_bytes / block_bytes.max(256)).max(1),
            cache: Vec::new(),
            places: vec![None; count as usize],
            hand: 0,
        })
    }

    /// The source image header, including its native transform.
    pub fn info(&self) -> &GeoTiffInfo {
        &self.raster.info
    }

    /// Geographic envelope as `[west, south, east, north]` in degrees.
    /// For UTM inputs this can include points outside the source rectangle.
    /// East less than west indicates a date-line crossing.
    pub fn bounds(&self) -> [f64; 4] {
        self.raster.bounds
    }

    /// Source image dimensions as `[rows, columns]`.
    pub fn shape(&self) -> [u32; 2] {
        self.raster.info.shape
    }

    /// Sample the containing pixel, skipping outside, NaN and GDAL no-data values.
    pub fn sample(&mut self, lon: f64, lat: f64) -> Result<Option<f32>, GeoTiffError> {
        let pixel = self.raster.pixel(lon, lat)?;
        self.value(pixel, NoDataPolicy::Preserve)
    }

    fn value(
        &mut self,
        pixel: Option<(u32, u32)>,
        policy: NoDataPolicy,
    ) -> Result<Option<f32>, GeoTiffError> {
        let Some((col, row)) = pixel else {
            return Ok(None);
        };
        // Only a successfully decoded pixel can clear an old observation.
        let x = col % self.block_width;
        let y = row % self.block_height;
        let (raster, pixels) = self.block(col, row)?;
        let value = raster.valid(pixels.get(x, y));
        Ok(match policy {
            NoDataPolicy::Preserve => value,
            NoDataPolicy::Clear => Some(value.unwrap_or(f32::NAN)),
        })
    }

    /// Read a nonempty source window in row-major order, starting at the
    /// north-west corner. Ranges are zero-based and exclude the end index.
    /// Supply exactly one value per pixel. Missing pixels become NaN.
    /// A decode error can leave the output partially filled.
    pub fn read_window(
        &mut self,
        rows: Range<u32>,
        cols: Range<u32>,
        output: &mut [f32],
    ) -> Result<(), GeoTiffError> {
        if rows.is_empty()
            || cols.is_empty()
            || rows.end > self.raster.info.shape[0]
            || cols.end > self.raster.info.shape[1]
            || rows.len().checked_mul(cols.len()) != Some(output.len())
        {
            return Err(GeoTiffError::InvalidWindow);
        }
        // Finish each tile or strip before loading another, even if the
        // cache holds just one block and the window spans many columns.
        for (top, block_rows) in block_spans(&rows, self.block_height) {
            for (left, block_cols) in block_spans(&cols, self.block_width) {
                let (raster, pixels) = self.block(left, top)?;
                let offset = (block_cols.start - cols.start) as usize;
                for row in block_rows.clone() {
                    let start = (row - rows.start) as usize * cols.len() + offset;
                    let line = &mut output[start..start + block_cols.len()];
                    for (cell, col) in line.iter_mut().zip(block_cols.clone()) {
                        let value = pixels.get(col - left, row - top);
                        *cell = raster.valid(value).unwrap_or(f32::NAN);
                    }
                }
            }
        }
        Ok(())
    }

    // Both sampling paths need the raster's no-data value and the block's pixels.
    fn block(&mut self, col: u32, row: u32) -> Result<(&Raster, &Pixels), GeoTiffError> {
        let index = row / self.block_height * self.blocks_across + col / self.block_width;
        let place = match self.places[index as usize] {
            Some(place) => place as usize,
            None => self.load(index)?,
        };
        let block = &mut self.cache[place];
        block.used = true;
        Ok((&self.raster, &block.pixels))
    }

    fn load(&mut self, index: u32) -> Result<usize, GeoTiffError> {
        // Evict before decoding so even a single-block budget is respected.
        if self.cache.len() == self.capacity {
            self.evict();
        }
        let pixels = read_block(&mut self.decoder, &self.raster, index)?;
        let place = self.cache.len();
        self.places[index as usize] = Some(place as u32);
        self.cache.push(Block {
            index,
            used: true,
            pixels,
        });
        Ok(place)
    }

    // Go around the cache to the next block that was not used since the last round.
    fn evict(&mut self) {
        loop {
            self.hand = (self.hand + 1) % self.cache.len();
            if !mem::take(&mut self.cache[self.hand].used) {
                break;
            }
        }
        let old = self.cache.swap_remove(self.hand);
        self.places[old.index as usize] = None;
        if let Some(moved) = self.cache.get(self.hand) {
            self.places[moved.index as usize] = Some(self.hand as u32);
        }
    }
}

impl World {
    /// Import a decoded GeoTIFF at the layer's native level in one commit.
    ///
    /// This stores what [`Self::write_from`] stores with [`GeoTiff::bounds`] and
    /// [`GeoTiff::sample`], and has the same limit of 2²⁸ candidate cells. It finds
    /// most pixels without projecting the cell, like [`Self::write_geotiff`].
    /// Missing pixels preserve previous values.
    pub async fn write_raster(
        &self,
        layer: &str,
        level: Level,
        raster: &GeoTiff,
    ) -> crate::Result<SnapshotId> {
        let store = self.writer().await?;
        let bounds = raster.bounds();
        stage_samples(&store, layer, bounds, level, Some(LIMIT), raster).await?;
        self.commit(&store, &message(layer)).await
    }

    /// Import a seekable GeoTIFF at the layer's native level in one commit.
    ///
    /// Like [`Self::write_from`], this samples each participating projection
    /// independently, including the 5 km overlaps. Missing samples preserve
    /// previous values. A no-op returns the base snapshot. A read or write
    /// error before commit leaves the branch unchanged, and so does a change
    /// that another program saves to one of the same chunks meanwhile.
    ///
    /// This path accepts more than 2²⁸ candidate cells. It visits one
    /// destination chunk at a time, so check the extent and resolution before
    /// importing. Source reads are synchronous while the session is open.
    /// To clear missing observations, use [`Self::write_geotiff_with_policy`].
    ///
    /// A UTM source imports into its own zone without projecting cells. In other
    /// zones, and for an EPSG:4326 source, only cells close to the edge of a
    /// pixel or to the end of the overlap are projected one by one.
    pub async fn write_geotiff(
        &self,
        layer: &str,
        level: Level,
        source: &mut GeoTiffReader<impl Read + Seek>,
    ) -> crate::Result<SnapshotId> {
        self.write_geotiff_with_policy(layer, level, source, NoDataPolicy::Preserve)
            .await
    }

    /// Import a GeoTIFF with an explicit policy for missing pixels.
    ///
    /// [`NoDataPolicy::Preserve`] is equivalent to [`Self::write_geotiff`].
    /// [`NoDataPolicy::Clear`] replaces missing samples with the layer's fill
    /// value, including any no-data padding inside the image rectangle.
    /// Only use it when the entire rectangle should be replaced.
    ///
    /// Both policies sample cell centres in each participating zone. The west
    /// and north edges are included, the east and south edges excluded. Cells
    /// outside that footprint are unchanged. A decode error aborts the import.
    ///
    /// ```no_run
    /// # use grid62::{GeoTiffReader, Level, NoDataPolicy, World};
    /// # async fn replace(world: &World) -> Result<(), Box<dyn std::error::Error>> {
    /// let file = std::fs::File::open("new-survey.tif")?;
    /// let mut dem = GeoTiffReader::new(std::io::BufReader::new(file), 8 << 20)?;
    /// let snapshot = world.write_geotiff_with_policy(
    ///     "elevation", Level::M25, &mut dem, NoDataPolicy::Clear,
    /// ).await?;
    /// # Ok(()) }
    /// ```
    pub async fn write_geotiff_with_policy(
        &self,
        layer: &str,
        level: Level,
        source: &mut GeoTiffReader<impl Read + Seek>,
        policy: NoDataPolicy,
    ) -> crate::Result<SnapshotId> {
        let store = self.writer().await?;
        let bounds = source.bounds();
        stage_samples(
            &store,
            layer,
            bounds,
            level,
            None,
            Survey { source, policy },
        )
        .await?;
        self.commit(&store, &message(layer)).await
    }
}

impl Import {
    /// Perform [`World::write_raster`] on the session opened by [`World::begin_import`].
    pub async fn write_raster(
        self,
        layer: &str,
        level: Level,
        raster: &GeoTiff,
    ) -> crate::Result<SnapshotId> {
        self.write_sampled(layer, raster.bounds(), level, Some(LIMIT), raster)
            .await
    }

    /// Perform [`World::write_geotiff_with_policy`] on the session opened by
    /// [`World::begin_import`]. The missing pixel policy and cache limits are unchanged.
    pub async fn write_geotiff_with_policy(
        self,
        layer: &str,
        level: Level,
        source: &mut GeoTiffReader<impl Read + Seek>,
        policy: NoDataPolicy,
    ) -> crate::Result<SnapshotId> {
        let bounds = source.bounds();
        self.write_sampled(layer, bounds, level, None, Survey { source, policy })
            .await
    }
}

impl Source for &GeoTiff {
    fn sample(&mut self, lon: f64, lat: f64) -> crate::Result<Option<f32>> {
        Ok(GeoTiff::sample(self, lon, lat))
    }

    fn zone(&self) -> Option<Zone> {
        self.raster.zone()
    }

    fn sample_projected(&mut self, x: f64, y: f64) -> crate::Result<Option<f32>> {
        let pixel = self.raster.pixel_in_zone(x, y);
        Ok(pixel.and_then(|pixel| self.value(pixel)))
    }

    fn shape(&self) -> Option<[u32; 2]> {
        Some(self.raster.info.shape)
    }

    fn locate(&self, lon: f64, lat: f64) -> Option<[f64; 2]> {
        self.raster.locate(lon, lat).ok()
    }

    fn sample_pixel(&mut self, [row, col]: [u32; 2]) -> crate::Result<Option<f32>> {
        Ok(self.value((col, row)))
    }
}

struct Survey<'a, R: Read + Seek> {
    source: &'a mut GeoTiffReader<R>,
    policy: NoDataPolicy,
}

impl<R: Read + Seek> Source for Survey<'_, R> {
    fn sample(&mut self, lon: f64, lat: f64) -> crate::Result<Option<f32>> {
        let pixel = self.source.raster.pixel(lon, lat)?;
        Ok(self.source.value(pixel, self.policy)?)
    }

    fn zone(&self) -> Option<Zone> {
        self.source.raster.zone()
    }

    fn sample_projected(&mut self, x: f64, y: f64) -> crate::Result<Option<f32>> {
        let pixel = self.source.raster.pixel_in_zone(x, y);
        Ok(self.source.value(pixel, self.policy)?)
    }

    fn shape(&self) -> Option<[u32; 2]> {
        Some(self.source.shape())
    }

    fn locate(&self, lon: f64, lat: f64) -> Option<[f64; 2]> {
        self.source.raster.locate(lon, lat).ok()
    }

    fn sample_pixel(&mut self, [row, col]: [u32; 2]) -> crate::Result<Option<f32>> {
        Ok(self.source.value(Some((col, row)), self.policy)?)
    }
}

#[derive(Debug)]
struct Raster {
    info: GeoTiffInfo,
    bounds: [f64; 4],
    utm: Option<Utm>,
    // Tiles or strips that a sparse file does not store. GDAL writes no block
    // that holds only no-data or zeros if SPARSE_OK is set.
    left_out: Vec<bool>,
}

impl Raster {
    fn read(tiff: &mut Decoder<impl Read + Seek>) -> Result<Self, GeoTiffError> {
        // Before the other checks: the commands that they advise can lose the mask.
        if has_mask(tiff)? {
            return Err(info::reject_mask(tiff)?);
        }
        let info = GeoTiffInfo::from_decoder(tiff)?;
        info.check()?;
        let [rows, cols] = info.shape;
        let [dx, _, west, _, dy, north] = info.transform;
        let east = west + f64::from(cols) * dx;
        let south = north + f64::from(rows) * dy;
        let extent = [west, south, east, north];
        let (utm, bounds) = match info.epsg {
            4326 => {
                // Origin plus count times step can round just past the edge.
                const SLACK: f64 = 1e-9;
                let inside = west >= -180. - SLACK
                    && east <= 180. + SLACK
                    && south >= -90. - SLACK
                    && north <= 90. + SLACK;
                if !inside {
                    return Err(Unsupported("invalid geographic extent"));
                }
                let bounds = [
                    west.max(-180.),
                    south.max(-90.),
                    east.min(180.),
                    north.min(90.),
                ];
                (None, bounds)
            }
            32601..=32660 | 32701..=32760 => {
                let (utm, bounds) = Utm::new(info.epsg, extent)?;
                (Some(utm), bounds)
            }
            epsg => {
                return Err(convert(
                    &format!("EPSG:{epsg}, expected EPSG:4326 or WGS 84 UTM"),
                    &format!(
                        "Reprojection repeats or drops some values. A source in metres keeps \
                         more of them with the site's UTM code in place of EPSG:4326. \
                         To reproject it, run gdalwarp -t_srs EPSG:4326 {TO_FLOAT32}"
                    ),
                ));
            }
        };
        let (offsets, sizes) = match tiff.get_chunk_type() {
            ChunkType::Strip => (Tag::StripOffsets, Tag::StripByteCounts),
            ChunkType::Tile => (Tag::TileOffsets, Tag::TileByteCounts),
        };
        // Some writers store no size for a strip that is there.
        let sizes = tiff.get_tag_u64_vec(sizes)?;
        let left_out = std::iter::zip(tiff.get_tag_u64_vec(offsets)?, sizes)
            .map(|block| block == (0, 0))
            .collect();
        Ok(Self {
            info,
            bounds,
            utm,
            left_out,
        })
    }

    fn pixel(&self, lon: f64, lat: f64) -> Result<Option<(u32, u32)>, GeoTiffError> {
        let [west, south, east, north] = self.bounds;
        if let Some(utm) = &self.utm {
            if !(south..=north).contains(&lat)
                || !lon.is_finite()
                || (lon - west).rem_euclid(360.) > (east - west).rem_euclid(360.)
            {
                return Ok(None);
            }
            let (x, y) = utm.xy(lon, lat)?;
            return Ok(self.pixel_at(x, y));
        }
        if !(west <= lon && lon < east && south < lat && lat <= north) {
            return Ok(None);
        }
        let [dx, _, x0, _, dy, y0] = self.info.transform;
        let [rows, cols] = self.info.shape;
        let [i, j, x, y] = self.info.tiepoint;
        Ok(Some((
            geographic_index(lon, x0, dx, cols, i, x) as u32,
            geographic_index(lat, y0, dy, rows, j, y) as u32,
        )))
    }

    // Row and column of a point, with fractions of a pixel. They can lie outside the image,
    // and rounding can put a point on the wrong side of an edge that it is close to.
    fn locate(&self, lon: f64, lat: f64) -> Result<[f64; 2], GeoTiffError> {
        let [dx, _, west, _, dy, north] = self.info.transform;
        let (x, y) = match &self.utm {
            Some(utm) => utm.xy(lon, lat)?,
            None => (lon, lat),
        };
        Ok([(y - north) / dy, (x - west) / dx])
    }

    fn zone(&self) -> Option<Zone> {
        Zone::new(self.utm.as_ref()?.zone).ok()
    }

    // Take easting and signed northing in the source's own zone.
    fn pixel_in_zone(&self, x: f64, y: f64) -> Option<(u32, u32)> {
        self.pixel_at(x, y + self.utm.as_ref()?.false_northing)
    }

    // Take the projected coordinates used in the file.
    fn pixel_at(&self, x: f64, y: f64) -> Option<(u32, u32)> {
        let [dx, _, x0, _, dy, y0] = self.info.transform;
        let [rows, cols] = self.info.shape;
        let col = utm::index(x - x0, dx);
        let row = utm::index(y - y0, dy);
        let inside = (0.0..f64::from(cols)).contains(&col) && (0.0..f64::from(rows)).contains(&row);
        inside.then_some((col as u32, row as u32))
    }

    fn valid(&self, value: f32) -> Option<f32> {
        // A no-data value outside the Float32 range becomes the largest finite
        // value or infinity when GDAL converts a raster, and not always the
        // same one in the tag as in the pixels.
        let finite = |value: f32| value.clamp(f32::MIN, f32::MAX);
        let nodata = self.info.nodata.map(finite) == Some(finite(value));
        (!value.is_nan() && !nodata).then_some(value)
    }
}

// A mask is another image of the file. GDAL applies one that says it is a mask and
// not a reduced image, and is as large as the first image. The masks of overviews
// are reduced images. The first image can hold others, and the rest form a chain.
fn has_mask(tiff: &mut Decoder<impl Read + Seek>) -> TiffResult<bool> {
    const REDUCED: u32 = 1;
    const MASK: u32 = 4;
    // GDAL skips what is damaged behind the first image, too.
    fn intact<T>(result: TiffResult<T>) -> TiffResult<Option<T>> {
        match result {
            Err(TiffError::IoError(e)) if e.kind() != ErrorKind::UnexpectedEof => {
                Err(TiffError::IoError(e))
            }
            result => Ok(result.ok()),
        }
    }
    let shape = tiff.dimensions()?;
    let held = intact(tiff.find_tag(Tag::SubIfd))?.flatten();
    let mut held = held
        .and_then(|images| images.into_ifd_vec().ok())
        .unwrap_or_default()
        .into_iter();
    let mut next = tiff.image_ifd().directory().next();
    // A damaged file can chain its images in a circle.
    for _ in 0..100 {
        let one_held = held.next();
        let Some(pointer) = one_held.or(next) else {
            break;
        };
        let image = intact(tiff.read_directory(pointer))?;
        if let Some(image) = &image {
            let mut tags = tiff.read_directory_tags(image);
            let mut tag = |tag| tags.find_tag_unsigned(tag).ok().flatten().unwrap_or(0);
            if tag(Tag::NewSubfileType) & (MASK | REDUCED) == MASK
                && (tag(Tag::ImageWidth), tag(Tag::ImageLength)) == shape
            {
                return Ok(true);
            }
        }
        if one_held.is_none() {
            next = image.and_then(|image| image.next());
        }
    }
    Ok(false)
}

// Bounds already select the half-open image. Division can round either way
// at an internal edge, so decide ownership by comparing the original degree
// coordinate with the nearest edge measured from the TIFF tiepoint.
fn geographic_index(value: f64, origin: f64, step: f64, count: u32, index: f64, tie: f64) -> f64 {
    let nearest = ((value - origin) / step).round();
    if nearest <= 0.0 {
        return 0.0;
    }
    if nearest >= f64::from(count) {
        return f64::from(count - 1);
    }
    let edge = tie + (nearest - index) * step;
    if (step > 0.0 && value < edge) || (step < 0.0 && value > edge) {
        nearest - 1.0
    } else {
        nearest
    }
}

// The bytes of one row of a tile or strip, with the padding of a tile that the
// right edge of the image cuts off.
fn row_bytes(tiff: &mut Decoder<impl Read + Seek>, index: u32) -> Result<usize, GeoTiffError> {
    let (cols, rows) = tiff.chunk_data_dimensions(index);
    let sample = tiff.image_chunk_buffer_layout(index)?.len / (cols as usize * rows as usize);
    Ok(tiff.chunk_dimensions().0 as usize * sample)
}

// Decode one tile or strip in a single read, and keep the padding at the end of
// its rows. `read_chunk` skips that padding, and `read_image` skips it or reads a
// tile into a wider image, so both read row by row. Many valid LZW streams then
// end in "no lzw end code found": https://github.com/image-rs/image-tiff/issues/395
fn read_block(
    tiff: &mut Decoder<impl Read + Seek>,
    raster: &Raster,
    index: u32,
) -> Result<Pixels, GeoTiffError> {
    let (cols, rows) = tiff.chunk_data_dimensions(index);
    if raster.left_out.get(index as usize) == Some(&true) {
        let value = raster.info.nodata.unwrap_or(0.);
        return Ok(Pixels::repeated(raster.info.sample_type, value, cols));
    }
    let row_bytes = row_bytes(tiff, index)?;
    if row_bytes.saturating_mul(rows as usize) > Limits::default().decoding_buffer_size {
        // With its padding, the block is over the limit of the decoder.
        return Pixels::new(tiff.read_chunk(index)?, cols, rows);
    }
    let mut data = DecodingResult::U8(Vec::new());
    tiff.read_chunk_to_buffer(&mut data, index, row_bytes)?;
    Pixels::new(data, tiff.chunk_dimensions().0, rows)
}

// Keep samples in their native representation so decoding never needs a
// second buffer to convert integer pixels to floats.
#[derive(Debug)]
struct Pixels {
    data: DecodingResult,
    // From one row to the next: more than the image has if a tile is padded, and
    // 0 if all rows are the same one.
    cols: u32,
}

impl Pixels {
    fn new(data: DecodingResult, cols: u32, rows: u32) -> Result<Self, GeoTiffError> {
        let len = match &data {
            DecodingResult::F32(v) => v.len(),
            DecodingResult::U8(v) => v.len(),
            DecodingResult::U16(v) => v.len(),
            DecodingResult::I16(v) => v.len(),
            _ => {
                return Err(Unsupported(
                    "expected uint8, uint16, int16 or float32 samples",
                ));
            }
        };
        if len as u64 != u64::from(cols) * u64::from(rows) {
            return Err(Unsupported("unexpected number of samples"));
        }
        Ok(Self { data, cols })
    }

    // A block with one value takes one row, which stands for all of them. Integer
    // samples hold the value rounded and within their range, as in GDAL.
    fn repeated(sample: Option<DecodingSampleType>, value: f32, cols: u32) -> Self {
        let len = cols as usize;
        let data = match sample {
            Some(DecodingSampleType::U8) => DecodingResult::U8(vec![value.round() as u8; len]),
            Some(DecodingSampleType::U16) => DecodingResult::U16(vec![value.round() as u16; len]),
            Some(DecodingSampleType::I16) => DecodingResult::I16(vec![value.round() as i16; len]),
            _ => DecodingResult::F32(vec![value; len]),
        };
        Self { data, cols: 0 }
    }

    fn get(&self, col: u32, row: u32) -> f32 {
        let i = row as usize * self.cols as usize + col as usize;
        match &self.data {
            DecodingResult::F32(v) => v[i],
            DecodingResult::U8(v) => f32::from(v[i]),
            DecodingResult::U16(v) => f32::from(v[i]),
            DecodingResult::I16(v) => f32::from(v[i]),
            _ => unreachable!("validated sample type"),
        }
    }
}
