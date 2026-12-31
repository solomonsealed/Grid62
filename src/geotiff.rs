//! Read a north-up WGS 84 raster for use with the geographic writer.

use std::{
    collections::VecDeque,
    io::{Read, Seek},
    ops::Range,
};

mod info;
mod utm;

use crate::{
    Import, Level, SnapshotId, World, Zone,
    write_from::{Source, message, stage_samples},
};
pub use info::GeoTiffInfo;
use info::{TO_FLOAT32, convert};
use utm::Utm;

use thiserror::Error;
use tiff::{
    TiffResult,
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
/// world.write_from("elevation", dem.bounds(), Level::M25,
///     |lon, lat| dem.sample(lon, lat)).await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
pub struct GeoTiff {
    raster: Raster,
    pixels: Pixels,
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
        let pixels = read_image(&mut tiff, &raster)?;
        Ok(Self { raster, pixels })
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
    pub fn sample(&self, lon: f64, lat: f64) -> Option<f32> {
        let (col, row) = self.raster.pixel(lon, lat).ok()??;
        self.raster.valid(self.pixels.get(col, row))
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
    cache: VecDeque<(u32, Pixels)>,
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
    /// Up to 128 blocks are retained. TIFF metadata, codec scratch space, the
    /// caller's buffers and Icechunk storage are separate. The TIFF decoder's
    /// default limits on individual blocks and tags still apply.
    pub fn new(reader: R, cache_bytes: usize) -> Result<Self, GeoTiffError> {
        let mut decoder = Decoder::new(reader)?;
        let raster = Raster::read(&mut decoder)?;
        let (block_width, block_height) = decoder.chunk_dimensions();
        let blocks_across = raster.info.shape[1].div_ceil(block_width);
        blocks_across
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
            capacity: (cache_bytes / block_bytes).clamp(1, 128),
            cache: VecDeque::new(),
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
        match self.cache.iter().position(|&(id, _)| id == index) {
            Some(0) => {}
            Some(i) => {
                let block = self.cache.remove(i).unwrap();
                self.cache.push_front(block);
            }
            None => {
                // Evict before decoding so even a single-block budget is respected.
                if self.cache.len() == self.capacity {
                    self.cache.pop_back();
                }
                let block = read_block(&mut self.decoder, &self.raster, index)?;
                self.cache.push_front((index, block));
            }
        }
        Ok((&self.raster, &self.cache[0].1))
    }
}

impl World {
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
    /// A UTM source imports fastest into its own zone, where each cell finds
    /// its pixel from projected metres. Cells in other zones, and all cells of
    /// an EPSG:4326 source, are located through longitude and latitude.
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
        Zone::new(self.source.raster.utm.as_ref()?.zone).ok()
    }

    fn sample_projected(&mut self, x: f64, y: f64) -> crate::Result<Option<f32>> {
        let pixel = self.source.raster.pixel_in_zone(x, y);
        Ok(self.source.value(pixel, self.policy)?)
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
        let info = GeoTiffInfo::from_decoder(tiff)?;
        info.check()?;
        if has_mask(tiff, info.shape)? {
            return Err(convert(
                "a mask that can hide pixels, expected no-data values",
                &format!("To write no-data in place of hidden pixels, run gdalwarp {TO_FLOAT32}"),
            ));
        }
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
        let sizes = match tiff.get_chunk_type() {
            ChunkType::Strip => Tag::StripByteCounts,
            ChunkType::Tile => Tag::TileByteCounts,
        };
        let left_out: Vec<bool> = tiff
            .get_tag_u64_vec(sizes)?
            .into_iter()
            .map(|size| size == 0)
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

// A mask is another image of the file. GDAL applies the one that says it is a mask
// and not a reduced image, and is as large as the first image. The masks of
// overviews are reduced images.
fn has_mask(tiff: &mut Decoder<impl Read + Seek>, [rows, cols]: [u32; 2]) -> TiffResult<bool> {
    const REDUCED: u32 = 1;
    const MASK: u32 = 4;
    let mut next = tiff.image_ifd().directory().next();
    // A damaged file can chain its images in a circle.
    for _ in 0..1000 {
        let Some(pointer) = next else { break };
        let image = tiff.read_directory(pointer)?;
        let mut tags = tiff.read_directory_tags(&image);
        let mut tag = |tag| Ok(tags.find_tag_unsigned::<u32>(tag)?.unwrap_or(0));
        let kind: TiffResult<u32> = tag(Tag::NewSubfileType);
        if kind? & (MASK | REDUCED) == MASK
            && [tag(Tag::ImageLength)?, tag(Tag::ImageWidth)?] == [rows, cols]
        {
            return Ok(true);
        }
        next = image.next();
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
        // No padding here: the decoder's limit does not hold for its size.
        let value = raster.info.nodata.unwrap_or(0.);
        return Ok(Pixels::filled(raster.info.sample_type, value, rows, cols));
    }
    let row_bytes = row_bytes(tiff, index)?;
    let mut data = DecodingResult::U8(Vec::new());
    tiff.read_chunk_to_buffer(&mut data, index, row_bytes)?;
    Pixels::new(data, tiff.chunk_dimensions().0, rows)
}

fn read_image(
    tiff: &mut Decoder<impl Read + Seek>,
    raster: &Raster,
) -> Result<Pixels, GeoTiffError> {
    let [rows, cols] = raster.info.shape;
    let (width, height) = tiff.chunk_dimensions();
    if cols <= width && rows <= height {
        return read_block(tiff, raster, 0);
    }
    let mut image = Pixels::filled(raster.info.sample_type, 0., rows, cols);
    let blocks = (0..rows)
        .step_by(height as usize)
        .flat_map(|row| (0..cols).step_by(width as usize).map(move |col| (row, col)));
    for (index, (row, col)) in (0..).zip(blocks) {
        image.paste(&read_block(tiff, raster, index)?, row, col);
    }
    Ok(image)
}

// Keep samples in their native representation so decoding never needs a
// second buffer to convert integer pixels to floats. Rows of a tile can be
// longer than the image.
#[derive(Debug)]
struct Pixels {
    data: DecodingResult,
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

    // Integer samples take the nearest value that they can hold, as in GDAL.
    fn filled(sample: Option<DecodingSampleType>, value: f32, rows: u32, cols: u32) -> Self {
        let len = rows as usize * cols as usize;
        let data = match sample {
            Some(DecodingSampleType::U8) => DecodingResult::U8(vec![value as u8; len]),
            Some(DecodingSampleType::U16) => DecodingResult::U16(vec![value as u16; len]),
            Some(DecodingSampleType::I16) => DecodingResult::I16(vec![value as i16; len]),
            _ => DecodingResult::F32(vec![value; len]),
        };
        Self { data, cols }
    }

    // Copy a block to its place in the image, without its padding.
    fn paste(&mut self, block: &Self, row: u32, col: u32) {
        fn copy<T: Copy>(image: &mut [T], cols: usize, col: usize, block: &[T], width: usize) {
            let len = width.min(cols - col);
            for (line, cells) in image.chunks_mut(cols).zip(block.chunks(width)) {
                line[col..col + len].copy_from_slice(&cells[..len]);
            }
        }
        let (cols, col, width) = (self.cols as usize, col as usize, block.cols as usize);
        let start = row as usize * cols;
        match (&mut self.data, &block.data) {
            (DecodingResult::F32(a), DecodingResult::F32(b)) => {
                copy(&mut a[start..], cols, col, b, width);
            }
            (DecodingResult::U8(a), DecodingResult::U8(b)) => {
                copy(&mut a[start..], cols, col, b, width);
            }
            (DecodingResult::U16(a), DecodingResult::U16(b)) => {
                copy(&mut a[start..], cols, col, b, width);
            }
            (DecodingResult::I16(a), DecodingResult::I16(b)) => {
                copy(&mut a[start..], cols, col, b, width);
            }
            _ => unreachable!("one sample type per image"),
        }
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
