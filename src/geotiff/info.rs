//! Read the first image's georeferencing and sample metadata before any
//! pixel I/O. Keep inspection separate from supported import formats.

use std::io::{Read, Seek};

use tiff::{
    ColorType,
    decoder::{Decoder, DecodingSampleType},
    tags::{CompressionMethod, Tag},
};

use super::{GeoTiffError, Unsupported};

/// Header of a single-band, north-up GeoTIFF with a scale and tiepoint.
///
/// Use [`Self::read`] to examine the declared codes even for a foreign CRS,
/// PixelIsPoint registration or unsupported compression. A readable header
/// alone does not guarantee that Grid62 can import the image.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct GeoTiffInfo {
    /// Geographic or projected CRS code from the GeoKey directory.
    pub epsg: u16,
    /// Raster registration code (1 for PixelIsArea, 2 for PixelIsPoint).
    pub registration: u16,
    /// Affine coefficients `[dx, 0, west, 0, -dy, north]` in source CRS units.
    /// The origin refers to the first pixel centre for PixelIsPoint headers.
    pub transform: [f64; 6],
    /// Image dimensions in `[rows, columns]` order.
    pub shape: [u32; 2],
    /// Native sample type reported by the TIFF decoder.
    pub sample_type: Option<DecodingSampleType>,
    /// TIFF compression code (1 for uncompressed).
    pub compression: u16,
    /// Declared GDAL no-data value, which may itself be NaN.
    pub nodata: Option<f32>,
    // Reconstructing the tiepoint from the rounded origin can move an edge.
    pub(super) tiepoint: [f64; 4],
}

impl GeoTiffInfo {
    /// Inspect a header without reading pixels or opening a write session.
    /// Invalid or ambiguous georeferencing is an error. For integer rasters
    /// this also rejects fractional no-data tags that round to a sample code.
    pub fn read(reader: impl Read + Seek) -> Result<Self, GeoTiffError> {
        Self::from_decoder(&mut Decoder::new(reader)?)
    }

    pub(super) fn from_decoder(tiff: &mut Decoder<impl Read + Seek>) -> Result<Self, GeoTiffError> {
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
                "expected north-up pixel scale and tiepoint tags, without ModelTransformationTag",
            ));
        }
        let (epsg, registration) = keys(&tiff.get_tag_u16_vec(Tag::GeoKeyDirectoryTag)?)?;
        let scale = tiff.get_tag_f64_vec(Tag::ModelPixelScaleTag)?;
        let tie = tiff.get_tag_f64_vec(Tag::ModelTiepointTag)?;
        let (&[dx, dy, _], &[i, j, _, x, y, _]) = (scale.as_slice(), tie.as_slice()) else {
            return Err(Unsupported("expected one pixel scale and one tiepoint"));
        };
        let west = x - i * dx;
        let north = y + j * dy;
        let east = west + f64::from(width) * dx;
        let south = north - f64::from(height) * dy;
        if !(west < east && south < north && east.is_finite() && south.is_finite()) {
            return Err(Unsupported("invalid extent or pixel scale"));
        }
        let sample_type = tiff.image_chunk_buffer_layout(0)?.sample_type;
        let nodata = tiff
            .find_tag(Tag::GdalNodata)?
            .map(|v| v.into_string())
            .transpose()?
            .map(|s| parse_nodata(&s, sample_type))
            .transpose()?;
        Ok(Self {
            epsg,
            registration,
            transform: [dx, 0., west, 0., -dy, north],
            shape: [height, width],
            sample_type,
            compression: tiff.find_tag_unsigned(Tag::Compression)?.unwrap_or(1),
            nodata,
            tiepoint: [i, j, x, y],
        })
    }

    pub(super) fn check(&self) -> Result<(), GeoTiffError> {
        use CompressionMethod::{Deflate, LZW, OldDeflate, PackBits};
        use DecodingSampleType::{F32, I16, U8, U16};

        if self.registration != 1 {
            return Err(Unsupported("expected PixelIsArea registration"));
        }
        if !matches!(self.sample_type, Some(U8 | U16 | I16 | F32)) {
            return Err(Unsupported(
                "expected uint8, uint16, int16 or float32 samples",
            ));
        }
        if !matches!(
            CompressionMethod::from_u16_exhaustive(self.compression),
            CompressionMethod::None | LZW | Deflate | OldDeflate | PackBits
        ) {
            return Err(GeoTiffError::UnsupportedCompression(self.compression));
        }
        Ok(())
    }
}

fn parse_nodata(text: &str, sample_type: Option<DecodingSampleType>) -> Result<f32, GeoTiffError> {
    use DecodingSampleType::{I16, U8, U16};

    let text = text.trim_end_matches('\0').trim();
    let value: f32 = text
        .parse()
        .map_err(|_| Unsupported("invalid GDAL_NODATA value"))?;
    // Every supported integer code round-trips through f32 exactly.
    let matches_code = match sample_type {
        Some(U8) => f32::from(value as u8) == value,
        Some(U16) => f32::from(value as u16) == value,
        Some(I16) => f32::from(value as i16) == value,
        _ => false,
    };
    if matches_code && !is_decimal_integer(text) {
        return Err(Unsupported(
            "fractional GDAL_NODATA rounds to an integer sample. Specify an exact no-data code",
        ));
    }
    Ok(value)
}

// Check the original decimal digits since even f64 can round a fraction
// to a whole number or underflow to zero. Trailing zeros cancel decimal places.
fn is_decimal_integer(text: &str) -> bool {
    let unsigned = text.trim_start_matches(['+', '-']);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let zeros = whole
        .bytes()
        .chain(fraction.bytes())
        .rev()
        .take_while(|&b| b == b'0')
        .count();
    zeros == whole.len() + fraction.len()
        || exponent
            .parse::<i64>()
            .is_ok_and(|e| e >= fraction.len() as i64 - zeros as i64)
}

// A key is [id, storage tag, count, value or offset]. Accept only inline
// scalar codes for the properties that identify the horizontal grid.
fn keys(directory: &[u16]) -> Result<(u16, u16), GeoTiffError> {
    let [1, 1, 0 | 1, count, entries @ ..] = directory else {
        return Err(Unsupported("invalid GeoKey directory header"));
    };
    if entries.len() != usize::from(*count) * 4 {
        return Err(Unsupported("invalid GeoKey directory size"));
    }
    let entries = entries.as_chunks::<4>().0;
    let code = |id| {
        let mut found = entries.iter().filter(|e| e[0] == id);
        match (found.next(), found.next()) {
            (None, _) => Ok(None),
            (Some([_, 0, 1, value]), None) => Ok(Some(*value)),
            _ => Err(Unsupported("duplicate or non-inline GeoKey code")),
        }
    };
    let registration = code(1025)?.ok_or(Unsupported("missing raster registration"))?;
    let geographic = code(2048)?;
    let projected = code(3072)?;
    let epsg = match (code(1024)?, geographic, projected) {
        (Some(2), Some(crs), None) if !matches!(crs, 32601..=32660 | 32701..=32760) => crs,
        (Some(1), _, Some(crs)) if crs != 4326 => crs,
        _ => {
            return Err(Unsupported(
                "missing or conflicting GeoTIFF model and CRS codes",
            ));
        }
    };
    if matches!(epsg, 4326 | 32601..=32660 | 32701..=32760)
        && (geographic.is_some_and(|id| id != 4326)
            || code(2050)?.is_some_and(|id| id != 6326)
            || code(2054)?.is_some_and(|id| id != 9102)
            || code(2056)?.is_some_and(|id| id != 7030)
            || code(3076)?.is_some_and(|id| id != 9001)
            || entries
                .iter()
                .any(|e| matches!(e[0], 2062 | 3074 | 3075 | 3077..=3095)))
    {
        return Err(Unsupported(
            "conflicting WGS 84 datum, units or projection parameters",
        ));
    }
    Ok((epsg, registration))
}
