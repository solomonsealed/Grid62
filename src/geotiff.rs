//! Read a north-up WGS 84 raster for use with the geographic writer.

use std::{
    collections::VecDeque,
    io::{Read, Seek},
    ops::Range,
};

use crate::{Level, SnapshotId, World};

use thiserror::Error;
use tiff::{
    ColorType,
    decoder::{Decoder, DecodingResult, DecodingSampleType, Limits},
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
pub enum NoDataPolicy {
    /// Keep the previous value when applying a patch.
    #[default]
    Preserve,
    /// Clear the previous value when replacing a survey rectangle.
    Clear,
}

/// A single-band, north-up EPSG:4326 GeoTIFF, decoded into memory.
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
        if u64::from(raster.cols) * u64::from(raster.rows) > 1 << 26 {
            return Err(Unsupported("expected 1 to 2²⁶ pixels"));
        }
        let pixels = Pixels::new(tiff.read_image()?, raster.cols, raster.rows)?;
        Ok(Self { raster, pixels })
    }

    /// Outer pixel edges as `[west, south, east, north]` in degrees.
    pub fn bounds(&self) -> [f64; 4] {
        self.raster.bounds
    }

    /// Sample the containing pixel. Outside, NaN and GDAL no-data samples
    /// return `None`, preserving existing values during [`crate::World::write_from`].
    pub fn sample(&self, lon: f64, lat: f64) -> Option<f32> {
        let (col, row) = self.raster.pixel(lon, lat)?;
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

impl<R: Read + Seek> GeoTiffReader<R> {
    /// Open the first image and validate its layout without decoding pixel data.
    ///
    /// `cache_bytes` bounds decoded source samples, including the block being
    /// loaded. It must fit the largest tile or strip in the source sample type.
    /// Up to 128 blocks are retained. TIFF metadata, codec scratch space, the
    /// caller's buffers and Icechunk storage are separate. The TIFF decoder's
    /// default limits on individual blocks and tags still apply.
    pub fn new(reader: R, cache_bytes: usize) -> Result<Self, GeoTiffError> {
        use DecodingSampleType::{F32, I16, U8, U16};

        let mut decoder = Decoder::new(reader)?;
        let raster = Raster::read(&mut decoder)?;
        let (block_width, block_height) = decoder.chunk_dimensions();
        let blocks_across = raster.cols.div_ceil(block_width);
        blocks_across
            .checked_mul(raster.rows.div_ceil(block_height))
            .ok_or(Unsupported("too many tiles or strips"))?;

        // The first block is always full-sized unless the image itself is
        // smaller. Right and bottom edge blocks omit any padding on decode.
        let layout = decoder.image_chunk_buffer_layout(0)?;
        if !matches!(layout.sample_type, Some(U8 | U16 | I16 | F32)) {
            return Err(Unsupported(
                "expected uint8, uint16, int16 or float32 samples",
            ));
        }
        if cache_bytes < layout.len {
            return Err(GeoTiffError::CacheTooSmall {
                required: layout.len,
                available: cache_bytes,
            });
        }
        let mut limits = Limits::default();
        limits.decoding_buffer_size = limits.decoding_buffer_size.min(layout.len);
        Ok(Self {
            decoder: decoder.with_limits(limits),
            raster,
            block_width,
            block_height,
            blocks_across,
            capacity: (cache_bytes / layout.len).min(128),
            cache: VecDeque::new(),
        })
    }

    /// Outer pixel edges as `[west, south, east, north]` in degrees.
    pub fn bounds(&self) -> [f64; 4] {
        self.raster.bounds
    }

    /// Source image dimensions as `[rows, columns]`.
    pub fn shape(&self) -> [u32; 2] {
        [self.raster.rows, self.raster.cols]
    }

    /// Sample the containing pixel, skipping outside, NaN and GDAL no-data values.
    pub fn sample(&mut self, lon: f64, lat: f64) -> Result<Option<f32>, GeoTiffError> {
        self.sample_with_policy(lon, lat, NoDataPolicy::Preserve)
    }

    fn sample_with_policy(
        &mut self,
        lon: f64,
        lat: f64,
        policy: NoDataPolicy,
    ) -> Result<Option<f32>, GeoTiffError> {
        let Some((col, row)) = self.raster.pixel(lon, lat) else {
            return Ok(None);
        };
        // Only a successfully decoded pixel can clear an old observation.
        let value = self.read_pixel(col, row)?;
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
            || rows.end > self.raster.rows
            || cols.end > self.raster.cols
            || rows.len().checked_mul(cols.len()) != Some(output.len())
        {
            return Err(GeoTiffError::InvalidWindow);
        }
        for (line, row) in output.chunks_exact_mut(cols.len()).zip(rows) {
            for (cell, col) in line.iter_mut().zip(cols.clone()) {
                *cell = self.read_pixel(col, row)?.unwrap_or(f32::NAN);
            }
        }
        Ok(())
    }

    fn read_pixel(&mut self, col: u32, row: u32) -> Result<Option<f32>, GeoTiffError> {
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
                let data = self.decoder.read_chunk(index)?;
                let (width, height) = self.decoder.chunk_data_dimensions(index);
                self.cache
                    .push_front((index, Pixels::new(data, width, height)?));
            }
        }
        let value = self.cache[0]
            .1
            .get(col % self.block_width, row % self.block_height);
        Ok(self.raster.valid(value))
    }
}

impl World {
    /// Import a seekable GeoTIFF at the layer's native level in one commit.
    ///
    /// Like [`Self::write_from`], this samples each participating projection
    /// independently, including the 5 km overlaps. Missing samples preserve
    /// previous values. A no-op returns the base snapshot. A read or write
    /// error before commit leaves the branch unchanged.
    ///
    /// This path accepts more than 2²⁸ candidate cells. It visits one
    /// destination chunk at a time, so check the extent and resolution before
    /// importing. Source reads are synchronous while the session is open.
    /// To clear missing observations, use [`Self::write_geotiff_with_policy`].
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
        self.write_sampled(layer, source.bounds(), level, None, |lon, lat| {
            Ok(source.sample_with_policy(lon, lat, policy)?)
        })
        .await
    }
}

#[derive(Debug)]
struct Raster {
    bounds: [f64; 4],
    step: [f64; 2],
    cols: u32,
    rows: u32,
    nodata: Option<f32>,
}

impl Raster {
    fn read(tiff: &mut Decoder<impl Read + Seek>) -> Result<Self, GeoTiffError> {
        let (width, height) = tiff.dimensions()?;
        if width == 0 || height == 0 {
            return Err(Unsupported("expected a nonempty image"));
        }
        if !matches!(tiff.colortype()?, ColorType::Gray(8 | 16 | 32))
            || tiff.get_tag_u32(Tag::PhotometricInterpretation)? != 1
        {
            return Err(Unsupported("expected a single BlackIsZero band"));
        }
        if tiff
            .find_tag_unsigned::<u16>(Tag::Orientation)?
            .unwrap_or(1)
            != 1
            || tiff.find_tag(Tag::ModelTransformationTag)?.is_some()
        {
            return Err(Unsupported(
                "expected north-up pixel scale and tiepoint tags",
            ));
        }
        check_keys(&tiff.get_tag_u16_vec(Tag::GeoKeyDirectoryTag)?)?;
        let scale = tiff.get_tag_f64_vec(Tag::ModelPixelScaleTag)?;
        let tie = tiff.get_tag_f64_vec(Tag::ModelTiepointTag)?;
        let (&[dx, dy, _], &[i, j, _, x, y, _]) = (scale.as_slice(), tie.as_slice()) else {
            return Err(Unsupported("expected one pixel scale and one tiepoint"));
        };
        let west = x - i * dx;
        let north = y + j * dy;
        let east = west + f64::from(width) * dx;
        let south = north - f64::from(height) * dy;
        if !(west >= -180.0
            && west < east
            && east <= 180.0
            && south >= -90.0
            && south < north
            && north <= 90.0)
        {
            return Err(Unsupported("invalid geographic extent or pixel scale"));
        }

        let nodata = tiff
            .find_tag(Tag::GdalNodata)?
            .map(|v| v.into_string())
            .transpose()?
            .map(|s| s.trim_end_matches('\0').trim().parse::<f32>())
            .transpose()
            .map_err(|_| Unsupported("invalid GDAL_NODATA value"))?;
        Ok(Self {
            bounds: [west, south, east, north],
            step: [dx, dy],
            cols: width,
            rows: height,
            nodata,
        })
    }

    fn pixel(&self, lon: f64, lat: f64) -> Option<(u32, u32)> {
        let [west, south, east, north] = self.bounds;
        if !(west <= lon && lon < east && south < lat && lat <= north) {
            return None;
        }
        let col = ((lon - west) / self.step[0]) as u32;
        let row = ((north - lat) / self.step[1]) as u32;
        (col < self.cols && row < self.rows).then_some((col, row))
    }

    fn valid(&self, value: f32) -> Option<f32> {
        (!value.is_nan() && self.nodata != Some(value)).then_some(value)
    }
}

// Keep samples in their native representation so decoding never needs a
// second buffer to convert integer pixels to floats.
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

// GeoKey directory entries contain [key, storage tag, count, value or offset].
// Require inline scalar codes for the properties that locate the raster.
fn check_keys(directory: &[u16]) -> Result<(), GeoTiffError> {
    let [1, 1, 0 | 1, count, keys @ ..] = directory else {
        return Err(Unsupported("invalid GeoKey directory header"));
    };
    if keys.len() != usize::from(*count) * 4 {
        return Err(Unsupported("invalid GeoKey directory size"));
    }
    let mut geographic = false;
    let mut area = false;
    let mut wgs84 = false;
    for &entry in keys.as_chunks::<4>().0 {
        match entry {
            [1024, 0, 1, 2] => geographic = true,
            [1025, 0, 1, 1] => area = true,
            [2048, 0, 1, 4326] => wgs84 = true,
            [2054, 0, 1, 9102] => (), // degrees
            [1024 | 1025 | 2048 | 2054 | 3072, ..] => {
                return Err(Unsupported(
                    "expected geographic EPSG:4326 in degrees with PixelIsArea registration",
                ));
            }
            _ => (),
        }
    }
    if !(geographic && area && wgs84) {
        return Err(Unsupported("missing geographic CRS or raster registration"));
    }
    Ok(())
}
