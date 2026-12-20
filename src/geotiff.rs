//! Read a north-up WGS 84 raster for use with the geographic writer.

use std::io::{Read, Seek};

use thiserror::Error;
use tiff::{
    ColorType,
    decoder::{Decoder, DecodingResult},
    tags::Tag,
};

/// Errors raised before a GeoTIFF can be sampled.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GeoTiffError {
    /// The TIFF decoder could not read the image or a required tag.
    #[error(transparent)]
    Decode(#[from] tiff::TiffError),
    /// The file falls outside the supported GeoTIFF subset.
    #[error("unsupported GeoTIFF: {0}")]
    Unsupported(&'static str),
}

use GeoTiffError::Unsupported;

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
    bounds: [f64; 4],
    step: [f64; 2],
    cols: usize,
    values: Vec<f32>,
}

impl GeoTiff {
    /// Decode the first image. Accepts uint8, uint16, int16 and float32 samples
    /// with PixelIsArea registration, one tiepoint and a positive pixel scale.
    pub fn read(reader: impl Read + Seek) -> Result<Self, GeoTiffError> {
        let mut tiff = Decoder::new(reader)?;
        let (width, height) = tiff.dimensions()?;
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 1 << 26 {
            return Err(Unsupported("expected 1 to 2²⁶ pixels"));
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
        let mut values = match tiff.read_image()? {
            DecodingResult::F32(v) => v,
            DecodingResult::U8(v) => v.into_iter().map(f32::from).collect(),
            DecodingResult::U16(v) => v.into_iter().map(f32::from).collect(),
            DecodingResult::I16(v) => v.into_iter().map(f32::from).collect(),
            _ => {
                return Err(Unsupported(
                    "expected uint8, uint16, int16 or float32 samples",
                ));
            }
        };
        if values.len() != width as usize * height as usize {
            return Err(Unsupported("unexpected number of samples"));
        }
        if let Some(fill) = nodata {
            for sample in &mut values {
                if *sample == fill {
                    *sample = f32::NAN;
                }
            }
        }
        Ok(Self {
            bounds: [west, south, east, north],
            step: [dx, dy],
            cols: width as usize,
            values,
        })
    }

    /// Outer pixel edges as `[west, south, east, north]` in degrees.
    pub fn bounds(&self) -> [f64; 4] {
        self.bounds
    }

    /// Sample the containing pixel. Outside, NaN and GDAL no-data samples
    /// return `None`, preserving existing values during [`crate::World::write_from`].
    pub fn sample(&self, lon: f64, lat: f64) -> Option<f32> {
        let [west, south, east, north] = self.bounds;
        if !(west <= lon && lon < east && south < lat && lat <= north) {
            return None;
        }
        let col = ((lon - west) / self.step[0]) as usize;
        let row = ((north - lat) / self.step[1]) as usize;
        if col >= self.cols || row >= self.values.len() / self.cols {
            return None;
        }
        let value = self.values[row * self.cols + col];
        (!value.is_nan()).then_some(value)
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
